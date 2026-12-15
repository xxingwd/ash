import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

// Render the real component without requiring a mutable Git repository or backend.
const entry = '\0virtual:git-history-test';
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'git-history-test',
      resolveId: (id) => (id === 'virtual:git-history-test' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
      import { createComponent, createSignal } from 'solid-js';
      import { render } from 'solid-js/web';
      import { GitHistory } from '/src/components/git-history.tsx';
      import { PreviewPanel } from '/src/components/preview-panel.tsx';
      import { createResourceView } from '/src/detail-state.ts';
      import { selectTextScale } from '/src/fonts.ts';
      window.setInterfaceScale = selectTextScale;
      import '/src/styles.css';
      import '/src/workspace.css';
      const hash = index => index.toString(16).padStart(40, '0');
      const commit = index => ({
        hash: hash(index), parents: index < 199 ? [hash(index + 1)] : [],
        subject: 'Commit ' + index, author: 'Fixture', committed_at: 1800000000 - index,
        refs: index === 0 ? ['HEAD -> main'] : [],
      });
      const [commits, setCommits] = createSignal(Array.from({ length: 200 }, (_, i) => commit(i)));
      const [active, setActive] = createSignal(hash(0));
      const [loading, setLoading] = createSignal(false);
      const [loaded, setLoaded] = createSignal(true);
      window.emptyHistory = () => setCommits([]);
      window.setHistoryLoading = setLoading;
      window.setHistoryLoaded = setLoaded;
      window.opened = [];
      window.refreshCommits = () => setCommits(commits().map(item => ({ ...item })));
      window.appendCommits = () => setCommits([...commits(), commit(200)]);
      window.removeCommit = index => setCommits(commits().filter(item => item.hash !== hash(index)));
      const [target, setTarget] = createSignal({ kind: 'file', directory: '/fixture', path: '/fixture/a.txt' });
      window.selectFile = path => setTarget({ kind: 'file', directory: '/fixture', path });
      render(() => createComponent(PreviewPanel, { get target() { return target(); }, view: createResourceView() }), document.querySelector('#preview'));
      render(() => createComponent(GitHistory, {
        get commits() { return commits(); }, get active() { return active(); },
        get loading() { return loading(); }, get loaded() { return loaded(); }, hasNext: false, onEndReached() {}, onRetry() {},
        onOpen(commit) { window.opened.push(commit.hash); setActive(commit.hash); },
      }), document.querySelector('#fixture'));
    `
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__git-history-test', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(`<!doctype html><html><body>
          <div id="preview" style="display:flex;flex-direction:column;width:350px;height:160px"></div>
          <button id="before">Before</button>
          <div id="fixture" style="display:flex;flex-direction:column;width:350px;height:240px"></div>
          <button id="after">After</button>
          <div id="blank" style="height:30px">Non-focusable background</div>
          <script type="module" src="/@id/__x00__virtual:git-history-test"></script>
        </body></html>`);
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
  });
  for (const touch of [false, true]) {
    const context = await browser.newContext({
      viewport: touch ? { width: 375, height: 812 } : { width: 1440, height: 960 },
      hasTouch: touch,
    });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    let fileRequests = 0;
    let releaseFile;
    let markFileArrived;
    const heldFile = new Promise((resolve) => {
      releaseFile = resolve;
    });
    const fileArrived = new Promise((resolve) => {
      markFileArrived = resolve;
    });
    await page.route('**/api/workspace/file?**', async (route) => {
      fileRequests++;
      if (fileRequests === 1) await route.fulfill({ status: 200, body: 'original file' });
      else {
        if (route.request().url().includes('path=%2Ffixture%2Fb.txt')) {
          markFileArrived();
          await heldFile;
        }
        await route.fulfill({
          status: 500,
          contentType: 'application/json',
          body: '{"error":"read failed"}',
        });
      }
    });
    await page.goto(`${server.resolvedUrls.local[0]}__git-history-test`);
    await page.locator('#preview .source-view').waitFor();
    const previewNode = await page.locator('#preview .source-view').elementHandle();
    await page.locator('#preview').getByRole('button', { name: '刷新预览' }).click();
    await page.locator('#preview').getByRole('alert').waitFor();
    assert.ok(
      await previewNode.evaluate((node) => node.isConnected),
      'Failed refresh keeps the same file viewer',
    );
    await page.locator('#preview').getByText('original file', { exact: true }).waitFor();
    const changedResponse = page.waitForResponse((response) =>
      response.url().includes('path=%2Ffixture%2Fb.txt'),
    );
    await page.evaluate(() => window.selectFile('/fixture/b.txt'));
    await fileArrived;
    assert.equal(
      await page.locator('#preview .source-view').count(),
      0,
      'A new target never shows old content while pending',
    );
    assert.equal(await page.getByText('正在读取文件…').count(), 0, 'A fast read does not show a loader');
    await page.getByText('正在读取文件…').waitFor();
    releaseFile();
    await changedResponse;
    await page.locator('#preview').getByRole('alert').waitFor();
    assert.equal(
      await page.locator('#preview .source-view').count(),
      0,
      'A different failed file never shows the old content',
    );
    const list = page.getByRole('listbox', { name: '提交历史' });
    await list.getByRole('option').first().waitFor();
    assert.ok((await list.getByRole('option').count()) < 30, 'Long history remains virtualized');
    const hash = (index) => index.toString(16).padStart(40, '0');
    const row = (index) => list.locator(`[data-hash="${hash(index)}"]`);
    const focused = (index) =>
      page.waitForFunction((hash) => document.activeElement?.getAttribute('data-hash') === hash, hash(index));
    const frames = () =>
      page.evaluate(
        () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
      );
    await page.locator('#before').focus();
    await page.keyboard.press('Tab');
    await focused(0);
    await page.evaluate(() => {
      window.focusGaps = [];
      window.removedFocused = [];
      const list = document.querySelector('[aria-label="提交历史"]');
      document.addEventListener(
        'focusout',
        (event) => {
          const from = event.target?.getAttribute?.('data-hash');
          if (from && !event.relatedTarget?.getAttribute?.('data-hash')) window.focusGaps.push(from);
        },
        true,
      );
      const observer = new MutationObserver((records) => {
        for (const record of records) {
          for (const node of record.removedNodes) {
            if (
              node.nodeType === 1 &&
              (node === document.activeElement || node.contains(document.activeElement))
            )
              window.removedFocused.push(node.getAttribute('data-hash'));
          }
        }
      });
      observer.observe(list, { childList: true, subtree: true });
    });
    const openedBeforeBurst = await page.evaluate(() => window.opened.length);
    for (let round = 0; round < 3; round++) {
      await row(0).focus();
      await focused(0);
      await page.keyboard.press('End');
      await focused(199);
      await frames();
      await page.keyboard.press('Home');
      await page.keyboard.press('ArrowUp');
      await page.keyboard.press('ArrowDown');
      await page.keyboard.press('ArrowUp');
      await page.keyboard.press('Enter');
    }
    const burst = await page.evaluate(
      (before) => ({
        gaps: window.focusGaps,
        removedFocused: window.removedFocused,
        active: document.activeElement?.getAttribute('data-hash'),
        connected: document.activeElement?.isConnected === true,
        opened: window.opened.slice(before),
        mounted: document.querySelectorAll('[aria-label="提交历史"] [role="option"]').length,
      }),
      openedBeforeBurst,
    );
    assert.deepEqual(burst.gaps, [], 'Fast navigation never drops focus between options');
    assert.deepEqual(burst.removedFocused, [], 'The focused option is not unmounted before focus moves');
    assert.equal(burst.active, hash(0), 'End, Home and arrows finish on the first commit');
    assert.equal(burst.connected, true);
    assert.ok(burst.mounted < 30, 'Fast navigation does not mount the full history');
    assert.deepEqual(
      burst.opened,
      [hash(0), hash(0), hash(0)],
      'Enter during fast navigation opens the focused commit once per round',
    );
    const home = await row(0).elementHandle();
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowUp');
    assert.ok(
      await home.evaluate((node) => node.isConnected && node === document.activeElement),
      'Arrow navigation keeps the same focused commit node',
    );
    await page.evaluate(() => {
      window.opened.length = 0;
      window.focusGaps.length = 0;
      window.removedFocused.length = 0;
    });
    await row(0).focus();
    await focused(0);
    await page.keyboard.press('ArrowDown');
    await focused(1);
    assert.equal(await row(0).getAttribute('aria-selected'), 'true', 'Navigation does not change selection');
    assert.deepEqual(await page.evaluate(() => window.opened), []);
    await page.keyboard.press('End');
    await focused(199);
    assert.equal(await row(199).getAttribute('aria-posinset'), '200');
    assert.equal(await row(199).getAttribute('aria-setsize'), '200');
    assert.ok(await list.evaluate((node) => node.scrollTop > 0), 'Off-screen navigation scrolls into view');
    await page.keyboard.press('Home');
    await focused(0);
    await page.keyboard.press('ArrowUp');
    await focused(0);
    await page.keyboard.press('ArrowDown');
    await focused(1);
    await page.keyboard.press('Enter');
    assert.deepEqual(await page.evaluate(() => window.opened), [hash(1)], 'Enter opens exactly once');
    await focused(1);
    await page.keyboard.press('Space');
    assert.deepEqual(
      await page.evaluate(() => window.opened),
      [hash(1), hash(1)],
      'Space reopens exactly once',
    );
    await row(1).click();
    assert.equal(
      (await page.evaluate(() => window.opened)).length,
      3,
      'Clicking the selected commit still opens it',
    );
    const original = await row(1).elementHandle();
    await page.evaluate(() => window.refreshCommits());
    assert.ok(
      await original.evaluate((node) => node.isConnected && node === document.activeElement),
      'Refresh retains the focused commit node',
    );
    assert.equal(await row(1).getAttribute('aria-selected'), 'true');
    await list.evaluate((node) => {
      node.scrollTop = node.scrollHeight;
    });
    await row(199).waitFor();
    assert.ok(
      await original.evaluate((node) => node.isConnected && node === document.activeElement),
      'Manual scrolling keeps the focused option mounted',
    );
    await page.evaluate(() => window.appendCommits());
    assert.ok(
      await original.evaluate((node) => node.isConnected && node === document.activeElement),
      'Appending commits retains focus and identity',
    );
    await page.keyboard.press('End');
    await focused(200);
    assert.equal(await row(200).getAttribute('aria-setsize'), '201');
    assert.equal(await row(200).locator('.commit-graph circle').count(), 1, 'Commit graph is preserved');
    assert.equal(await row(200).evaluate((node) => node.getBoundingClientRect().height), touch ? 44 : 38);
    for (const percent of [50, 150, 100]) {
      await page.evaluate((value) => window.setInterfaceScale(value), percent);
      await focused(200);
      await row(199).waitFor();
      const expected = Math.max(touch ? 44 : 0, (38 * percent) / 100);
      assert.deepEqual(
        await row(200).evaluate((node) => {
          const rect = node.getBoundingClientRect();
          const previous = node.parentElement.querySelector(
            `[data-hash="${(199).toString(16).padStart(40, '0')}"]`,
          );
          return [rect.height, rect.top - previous.getBoundingClientRect().top];
        }),
        [expected, expected],
        `row height and virtual placement agree at ${percent}%`,
      );
    }
    await page.keyboard.press('ArrowUp');
    await focused(199);
    assert.equal(await row(200).getAttribute('aria-selected'), 'false');
    await page.keyboard.press('Tab');
    assert.equal(
      await page.evaluate(() => document.activeElement?.id),
      'after',
      'Listbox is a single Tab stop',
    );
    await page.evaluate(() => window.refreshCommits());
    assert.equal(
      await page.evaluate(() => document.activeElement?.id),
      'after',
      'A background refresh does not steal focus',
    );
    await page.keyboard.press('Shift+Tab');
    await focused(199);
    // Let Kobalte's 500 ms typeahead window from the earlier Space expire.
    await page.waitForTimeout(550);
    const openedBeforeSearch = await page.evaluate(() => window.opened.length);
    await page.keyboard.type('Commit 150', { delay: 20 });
    await focused(150);
    assert.equal(
      await page.evaluate(() => window.opened.length),
      openedBeforeSearch,
      'Spaces inside typeahead do not open intermediate matches',
    );
    await page.keyboard.press('Enter');
    assert.equal(await page.evaluate(() => window.opened.at(-1)), hash(150));
    await page.waitForTimeout(550);
    const openedBeforeSpace = await page.evaluate(() => window.opened.length);
    await page.keyboard.press('Space');
    assert.equal(
      await page.evaluate(() => window.opened.length),
      openedBeforeSpace + 1,
      'Space still activates once after the typeahead window expires',
    );
    await page.evaluate(() => window.removeCommit(150));
    await focused(151);
    await page.locator('#blank').click();
    await list.evaluate((node) => {
      node.scrollTop = node.scrollHeight;
    });
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    assert.ok(
      await page.evaluate(() => document.activeElement === document.body),
      'Scrolling after an intentional blur does not reuse a stale removed option',
    );
    assert.ok(
      await list.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop <= 1),
      'Scrolling after removal is not pulled back to the replacement option',
    );
    await row(151).focus();
    await focused(151);
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    await page.keyboard.press('ArrowDown');
    await focused(152);
    await page.locator('#after').focus();
    await page.evaluate(() => window.removeCommit(152));
    assert.equal(
      await page.evaluate(() => document.activeElement?.id),
      'after',
      'Removing a previously focused commit never steals external focus',
    );
    await page.keyboard.press('Shift+Tab');
    await page.keyboard.press('End');
    await focused(200);
    await page.evaluate(() => window.removeCommit(200));
    await focused(199);
    await page.evaluate(() => window.emptyHistory());
    const empty = page.getByText('还没有提交', { exact: true });
    await empty.waitFor();
    const emptyNode = await empty.elementHandle();
    await page.evaluate(() => window.setHistoryLoading(true));
    assert.ok(
      await emptyNode.evaluate((node) => node.isConnected),
      'Refreshing empty history retains its empty state',
    );
    await page.waitForTimeout(1100);
    assert.ok(
      await emptyNode.evaluate((node) => node.isConnected),
      'Slow empty refresh retains the same node',
    );
    assert.equal(await page.getByText('正在读取提交历史…').count(), 0);
    await page.evaluate(() => {
      window.setHistoryLoading(false);
      window.setHistoryLoaded(false);
      window.setHistoryLoading(true);
    });
    assert.equal(await page.getByText('正在读取提交历史…').count(), 0, 'Fast initial read has no loader');
    await page.getByText('正在读取提交历史…').waitFor();
    await page.evaluate(() => {
      window.setHistoryLoading(false);
      window.setHistoryLoaded(true);
    });
    await empty.waitFor();
    assert.deepEqual(errors, []);
    await context.close();
  }
  console.log(
    'Git history keyboard, virtualization, selection and identity checks passed (desktop and touch).',
  );
} finally {
  await browser?.close();
  await server.close();
}
