import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import {
  makeMessage,
  textPart,
  toolPart,
  zeroUsage,
  mockConversation,
  waitForApp,
  rpcCall,
  setTheme,
  expandProcesses,
} from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory?.startsWith('/tmp/'), 'Use an isolated browser fixture');
await mkdir(`${directory}/tool-fixture`, { recursive: true });
await writeFile(
  `${directory}/tool-fixture/a.txt`,
  Array.from({ length: 40 }, (_, i) => `Line ${i + 1}`).join('\n'),
);
await writeFile(`${directory}/tool-fixture/b.txt`, 'Other file\n');
const longEditPath = `tool-fixture/${'long-edit-path-'.repeat(10)}.txt`;
await writeFile(`${directory}/${longEditPath}`, 'Other file\n');
await rpcCall(base, 'project/create', { directory });
const ok = (text) => ({ kind: 'ok', text, attachments: [], messages: [] });
const call = (id, name, args, result = ok('done')) => ({ id, name, arguments: args, result });
const read = (id) => call(id, 'read', { path: 'tool-fixture/b.txt' }, ok('Other file'));
const tools = [
  call(
    'read-a',
    'read',
    { path: `${directory}/tool-fixture/a.txt`, offset: 10, limit: 3 },
    ok('Historical read output'),
  ),
  call('read-missing', 'read', { path: '../missing.txt' }, { kind: 'error', error: 'File does not exist' }),
  call(
    'bash',
    'bash',
    {
      command:
        'printf "hello" && git status --short\n' +
        'long argument '.repeat(30) +
        'unbroken-argument-'.repeat(8),
      cwd: 'tool-fixture',
    },
    ok('hello'),
  ),
  call(
    'grep',
    'grep',
    { pattern: 'Line (10|20)', path: 'tool-fixture', include: '*.txt' },
    ok('Found 2 matching lines\n\ntool-fixture/a.txt:\n  Line 10: Line 10\n  Line 20: Line 20'),
  ),
  call(
    'glob',
    'glob',
    { pattern: '**/*.txt', path: 'tool-fixture' },
    ok('Found 2 files\ntool-fixture/a.txt\ntool-fixture/b.txt'),
  ),
  call('edit', 'edit', {
    path: `${directory}/${longEditPath}`,
    edits: [
      { oldText: 'context\nOther\nend\n', newText: 'context\nUpdated\nend\n' },
      { oldText: 'old tail', newText: 'new tail' },
    ],
  }),
  call('edit-again', 'edit', {
    path: 'tool-fixture/b.txt',
    edits: [{ oldText: 'Updated', newText: 'Latest edit only' }],
  }),
  call('write', 'write', { path: 'tool-fixture/b.txt', content: 'New content' }),
  call(
    'web',
    'webfetch',
    { url: 'https://example.invalid/%E4%B8%AD%E6%96%87?q=%E6%B5%8B%E8%AF%95%2F' },
    ok('# Retrieved page\n\n[Reference](https://example.invalid/reference)'),
  ),
  call('unknown', 'mcp__fixture__query', { query: 'project notes', limit: 3 }),
  call('unsafe', 'webfetch', { url: 'javascript:alert(1)' }, { kind: 'error', error: 'Invalid URL' }),
  read('tail'),
];
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
const errors = [];
page.on('pageerror', (e) => errors.push(e.message));
async function checkReadContinuity() {
  const readsPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  readsPage.on('pageerror', (e) => errors.push(e.message));
  const many = Array.from({ length: 20 }, (_, index) =>
    call(`many-${index}`, 'read', {
      path:
        index === 1 ? `tool-fixture/${'long-read-path-'.repeat(10)}.txt` : `tool-fixture/many-${index}.txt`,
    }),
  );
  await Promise.all(
    many.map((tool, index) => writeFile(`${directory}/${tool.arguments.path}`, `Read target ${index}\n`)),
  );
  const fixture = await mockConversation(readsPage, 'Inspect many files.', {
    directory,
    tools: many.slice(0, 1),
  });
  await readsPage.goto(base);
  await waitForApp(readsPage);
  await expandProcesses(readsPage);
  const group = readsPage.locator('.tool-card');
  const originalGroup = await group.elementHandle();
  const originalHeader = await group.locator('.tool-card-header').elementHandle();
  const first = group.locator('.tool-card-header a').first();
  assert.equal(await group.locator('.tool-card-header a').count(), 1);
  await first.focus();
  const originalLink = await first.elementHandle();
  await first.evaluate((node) => {
    window.readLinkRemoved = false;
    const observer = new MutationObserver((records) => {
      if (records.some((record) => [...record.removedNodes].some((removed) => removed.contains(node))))
        window.readLinkRemoved = true;
    });
    observer.observe(document.querySelector('#conversation'), { childList: true, subtree: true });
    window.readObserver = observer;
  });
  fixture.message.parts.push(toolPart(many[1]));
  fixture.emit(fixture.message);
  await readsPage.waitForFunction(
    () => document.querySelectorAll('.tool-card-header a').length === 2,
  );
  assert.ok(
    await originalGroup.evaluate((node) => node.isConnected),
    'The first grouping retains the singleton read card',
  );
  assert.ok(
    await originalHeader.evaluate((node) => node.isConnected),
    'The first grouping retains the singleton read header',
  );
  assert.ok(
    await originalLink.evaluate((node) => node.isConnected && node === document.activeElement),
    'The first grouping preserves the completed singleton read link and its focus',
  );
  assert.equal(
    await readsPage.evaluate(() => window.readLinkRemoved),
    false,
    'The singleton link is never removed while the read group first forms',
  );
  fixture.message.parts.push(...many.slice(2).map(toolPart));
  fixture.emit(fixture.message);
  await readsPage.waitForFunction(
    () => document.querySelectorAll('.tool-card-header a').length === 20,
  );
  fixture.message.parts.push(
    toolPart(
      call(
        'many-error',
        'read',
        { path: 'tool-fixture/missing.txt' },
        { kind: 'error', error: 'Read failed after successful calls' },
      ),
    ),
  );
  fixture.emit(fixture.message);
  await readsPage.locator('.tool-card.failed').waitFor();
  assert.ok(
    await originalGroup.evaluate((node) => node.isConnected),
    'Appending a failed read retains the existing group',
  );
  assert.ok(
    await originalHeader.evaluate((node) => node.isConnected),
    'Appending a failed read retains the existing header',
  );
  assert.ok(
    await originalLink.evaluate((node) => node.isConnected && node === document.activeElement),
    'Appending a failed read preserves the focused file link',
  );
  assert.equal(
    await readsPage.evaluate(() => {
      window.readObserver.disconnect();
      return window.readLinkRemoved;
    }),
    false,
    'The focused link is never removed during the update',
  );
  const disclosure = group.locator('.tool-files button.tool-file');
  assert.equal(await disclosure.getAttribute('aria-label'), 'Read，tool-fixture/missing.txt，1 次工具调用失败');
  await disclosure.focus();
  await readsPage.keyboard.press('Enter');
  await group.getByRole('alert').getByText('Read failed after successful calls', { exact: true }).waitFor();
  await readsPage.keyboard.press('Space');
  await group.locator('.tool-card-body').waitFor({ state: 'hidden' });
  assert.ok(
    await disclosure.evaluate((node) => node === document.activeElement),
    'Toggling error details retains keyboard focus',
  );
  for (const theme of ['light', 'dark']) {
    await readsPage.setViewportSize({ width: 1440, height: 960 });
    await setTheme(readsPage, theme);
    await readsPage.waitForFunction(() => document.activeElement.id === 'show-settings');
    for (const width of [1440, 375, 320]) {
      await readsPage.setViewportSize({ width, height: 812 });
      const links = group.locator('.tool-card-header a');
      const boxes = await links.evaluateAll((nodes) =>
        nodes.map((node) => {
          const box = node.getBoundingClientRect();
          return {
            left: box.left,
            right: box.right,
            top: box.top,
            bottom: box.bottom,
            width: box.width,
            height: box.height,
          };
        }),
      );
      const name = await group.locator('.tool-name').boundingBox();
      assert.ok(
        name.y < boxes[0].bottom && name.y + name.height > boxes[0].top,
        'Read stays on the first file line',
      );
      assert.ok(
        boxes.every((box, index) => {
          if (!index) return true;
          const previous = boxes[index - 1];
          return box.top >= previous.bottom - 1
            ? Math.abs(box.left - boxes[0].left) < 2
            : box.left >= previous.right - 1;
        }),
        'Read files fill the current line and wrap below the first file',
      );
      assert.ok(
        boxes.every(
          (box, index) =>
            !index || box.top >= boxes[index - 1].bottom - 1 || box.left >= boxes[index - 1].right - 1,
        ),
        'Read link hit areas never overlap',
      );
      if (width <= 700)
        assert.ok(
          await links.evaluateAll((nodes) =>
            nodes.every((node) => {
              const label = node.querySelector('.tool-file-label');
              const style = getComputedStyle(label);
              return Math.abs(label.getBoundingClientRect().height - parseFloat(style.lineHeight)) <= 2;
            }),
          ),
          'Mobile read links keep a compact single-line height',
        );
      await links.first().focus();
      for (const link of await links.all()) {
        assert.ok(
          await link.evaluate((node) => {
            const box = node.getBoundingClientRect(),
              viewport = node.closest('.tool-files').getBoundingClientRect();
            return node === document.activeElement && box.right > viewport.left && box.left < viewport.right;
          }),
          'Tab navigation keeps every read link visible in the scroll area',
        );
        await link.scrollIntoViewIfNeeded();
        assert.ok(
          await link.evaluate((node) => {
            const box = node.getBoundingClientRect();
            return node.contains(
              document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2),
            );
          }),
          'Every read link has its own reachable click target',
        );
        await readsPage.keyboard.press('Tab');
      }
      for (const index of [0, 19]) {
        await links.nth(index).scrollIntoViewIfNeeded();
        const box = await links.nth(index).boundingBox();
        await readsPage.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
        await readsPage
          .locator('.source-view:visible [data-content]')
          .filter({ hasText: `Read target ${index}` })
          .first()
          .waitFor();
        assert.equal(
          await disclosure.getAttribute('aria-expanded'),
          'false',
          'Opening a file does not expand tool details',
        );
        if (width <= 1050) await readsPage.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
      }
      assert.equal(
        await group.locator('.tool-files').evaluate((node) => node.scrollWidth <= node.clientWidth + 1),
        true,
        'Read files wrap instead of scrolling sideways',
      );
      assert.ok(
        await group.locator('.tool-file-label').evaluateAll((nodes) =>
          nodes.every((node) => {
            const style = getComputedStyle(node);
            return (
              style.whiteSpace === 'nowrap' &&
              node.getBoundingClientRect().height <= parseFloat(style.lineHeight) + 4
            );
          }),
        ),
        'Each read path stays on one line',
      );
      await readsPage.screenshot({ path: `../tmp/ui-review/read-group-${theme}-${width}.png` });
    }
  }
  await readsPage.close();
}
async function checkFailedReadGrouping() {
  const readsPage = await browser.newPage({ viewport: { width: 375, height: 812 } });
  readsPage.on('pageerror', (e) => errors.push(e.message));
  const path = `tool-fixture/${'long-failed-read-'.repeat(10)}.txt`;
  const failed = call('failed-first', 'read', { path }, { kind: 'error', error: 'First read failed' });
  const fixture = await mockConversation(readsPage, 'Inspect failed read grouping.', {
    directory,
    tools: [failed],
  });
  await readsPage.goto(base);
  await waitForApp(readsPage);
  await expandProcesses(readsPage);
  const card = readsPage.locator('.tool-card[data-tool="read"]');
  const button = card.locator('button.tool-block');
  assert.equal(await button.locator('.tool-file-label').getAttribute('title'), path, 'A long failed singleton exposes its full path');
  await button.focus();
  await readsPage.keyboard.press('Enter');
  await card.getByRole('alert').getByText('First read failed', { exact: true }).waitFor();
  const original = await button.elementHandle();
  await button.evaluate((node) => {
    window.failedReadRemoved = false;
    const observer = new MutationObserver((records) => {
      if (records.some((record) => [...record.removedNodes].some((removed) => removed.contains(node))))
        window.failedReadRemoved = true;
    });
    observer.observe(document.querySelector('#conversation'), { childList: true, subtree: true });
    window.failedReadObserver = observer;
  });
  fixture.message.parts.push(toolPart(read('after-failed')));
  fixture.emit(fixture.message);
  await readsPage.waitForFunction(() => document.querySelectorAll('.tool-card[data-tool="read"] .tool-file').length === 2);
  assert.ok(await original.evaluate((node) => node.isConnected && node === document.activeElement),
    'Grouping retains the failed singleton button and its focus');
  assert.equal(await original.getAttribute('aria-expanded'), 'true', 'Grouping preserves expanded error details');
  assert.ok(await card.getByRole('alert').getByText('First read failed', { exact: true }).isVisible());
  assert.equal(await readsPage.evaluate(() => {
    window.failedReadObserver.disconnect();
    return window.failedReadRemoved;
  }), false, 'Grouping never removes the focused failed button');
  await readsPage.close();
}
async function checkReadFailures() {
  const failuresPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  failuresPage.on('pageerror', (e) => errors.push(e.message));
  await mockConversation(failuresPage, 'Inspect invalid read calls.', {
    directory,
    tools: [
      read('valid-read'),
      call(
        'failed-read',
        'read',
        { path: 'tool-fixture/missing.txt' },
        { kind: 'error', error: 'Failed to read the requested file' },
      ),
      call(
        'missing-read-path',
        'read',
        {},
        { kind: 'error', error: 'Missing required path argument' },
      ),
    ],
  });
  await failuresPage.goto(base);
  await waitForApp(failuresPage);
  await expandProcesses(failuresPage);
  const group = failuresPage.locator('.tool-card[data-tool="read"]');
  const failedFiles = group.locator('.tool-card-header button.tool-file');
  assert.equal(await failedFiles.count(), 2, 'A failed read without a path remains in the header');
  const missingPath = failedFiles.last();
  assert.ok(await missingPath.isVisible(), 'A missing-path failure remains visible');
  assert.ok(
    (await missingPath.innerText()).trim().length > 0,
    'A missing-path failure has a visible fallback label rather than an empty control',
  );
  assert.equal(
    await missingPath.getAttribute('aria-label'),
    'Read，无路径，2 次工具调用失败',
    'The missing-path failure retains an accessible error description',
  );
  assert.equal(
    await failedFiles.first().getAttribute('aria-label'),
    'Read，tool-fixture/missing.txt，2 次工具调用失败',
    'Each grouped failure identifies its path and the failure count',
  );
  assert.notEqual(
    await failedFiles.first().getAttribute('aria-label'),
    await missingPath.getAttribute('aria-label'),
    'Grouped failures have distinct accessible names',
  );
  assert.equal(await missingPath.getAttribute('aria-expanded'), 'false');
  await missingPath.focus();
  await failuresPage.keyboard.press('Enter');
  await group
    .getByRole('alert')
    .getByText('Missing required path argument', { exact: true })
    .waitFor();
  assert.equal(
    await missingPath.getAttribute('aria-expanded'),
    'true',
    'Activating the missing-path failure opens its error details',
  );
  for (const theme of ['light', 'dark']) {
    await setTheme(failuresPage, theme);
    assert.ok(
      await failedFiles.evaluateAll((nodes) => {
        const probe = document.createElement('span');
        probe.style.color = 'var(--danger)';
        document.body.append(probe);
        const danger = getComputedStyle(probe).color;
        probe.remove();
        return nodes.every(
          (node) => getComputedStyle(node.querySelector('.tool-file-label')).color === danger,
        );
      }),
      `Failed read labels use the danger color in the ${theme} theme`,
    );
  }
  await failuresPage.close();
}
try {
  await mkdir('../tmp/ui-review', { recursive: true });
  await checkReadFailures();
  await checkFailedReadGrouping();
  await checkReadContinuity();
  const fixture = await mockConversation(page, 'Inspect the project.', { directory, tools });
  await page.route('https://example.invalid/**', (route) =>
    route.fulfill({ contentType: 'text/html', body: '<h1>Tool website</h1>' }),
  );
  await page.goto(base);
  await waitForApp(page);
  await expandProcesses(page);
  const tool = (name) => page.locator(`.tool-card[data-tool="${name}"]`);
  const header = (name) => tool(name).locator(':scope > .tool-card-header');
  assert.equal(
    await header('bash').locator('svg').count(),
    0,
    'Default tool headers stay plain without trailing controls',
  );
  assert.equal(
    await header('bash').locator('.tool-block').count(),
    1,
    'The content block is the only control',
  );
  for (const name of ['edit', 'write']) {
    assert.equal(
      await header(name).locator('button.tool-name, a.tool-name').count(),
      0,
      'Tool names are labels inside the content block',
    );
    assert.equal(await header(name).locator('.tool-block').count(), await header(name).count());
    assert.equal(await tool(name).locator('.tool-card-body').count(), 0);
  }
  assert.match(await header('bash').innerText(), /printf "hello" && git status --short/);
  assert.match(await header('grep').innerText(), /Line \(10\|20\)/);
  assert.equal(
    await header('grep').locator('.tool-hint').innerText(),
    'Line (10|20) tool-fixture *.txt',
    'Grep previews preserve pattern, path and include in order',
  );
  assert.match(await header('mcp__fixture__query').innerText(), /query: project notes/);
  assert.equal(await tool('read').count(), 2, 'Adjacent reads share one row');
  const reads = tool('read').first();
  assert.equal(await reads.locator('.tool-files .tool-file').count(), 2);
  assert.equal(
    await reads.locator('.tool-card-header a').count(),
    1,
    'Only a successful grouped read opens from its file name',
  );
  const readFailure = reads.locator('.tool-files button.tool-file');
  assert.equal(
    await readFailure.getAttribute('aria-label'),
    'Read，../missing.txt，1 次工具调用失败',
    'Grouped reads retain an accessible failure description',
  );
  assert.equal(
    await reads.locator('.tool-card-header svg').count(),
    0,
    'Failed tool headers stay plain without an icon',
  );
  assert.doesNotMatch(await reads.locator('.tool-card-header').innerText(), /失败/);
  assert.equal(
    await header('bash').getByRole('img').count(),
    0,
    'Successful tools have no failure indicator',
  );
  assert.equal(
    await header('webfetch').last().locator('a').count(),
    0,
    'Non-HTTP URLs do not open a preview',
  );

  const fileLink = reads.getByRole('link', { name: 'tool-fixture/a.txt:10–12', exact: true });
  assert.equal(
    await fileLink.evaluate((node) => getComputedStyle(node).textDecorationLine),
    'none',
    'Grouped file names stay plain until hover',
  );
  await fileLink.hover();
  assert.ok(
    await fileLink.evaluate((node) => {
      const label = node.querySelector('.tool-file-label');
      return (
        getComputedStyle(node).textDecorationLine === 'none' &&
        getComputedStyle(label).textDecorationLine.includes('underline')
      );
    }),
    'Grouped file names underline only their label',
  );
  const singleRead = tool('read').nth(1).locator('a.tool-block');
  await singleRead.hover();
  assert.ok(
    await singleRead.evaluate(
      (node) =>
        getComputedStyle(node).textDecorationLine === 'none' &&
        getComputedStyle(node.querySelector('.tool-file-label')).textDecorationLine.includes('underline') &&
        getComputedStyle(node.querySelector('.tool-name')).textDecorationLine === 'none',
    ),
    'A single read underlines only its path',
  );
  assert.equal(
    new URL(await fileLink.getAttribute('href'), base).searchParams.get('path'),
    `${directory}/tool-fixture/a.txt`,
    'Relative labels retain the original read target',
  );
  const outsidePath = `${directory.slice(0, directory.lastIndexOf('/'))}/missing.txt`;
  assert.ok((await readFailure.innerText()).includes(outsidePath), 'Failed read labels stay absolute');
  await reads.locator('.tool-name').click();
  assert.equal(
    await readFailure.getAttribute('aria-expanded'),
    'false',
    'The grouped Read label does not expand details',
  );
  await fileLink.click();
  await page.locator('.source-view:visible [data-content]').first().waitFor();
  assert.equal(
    await readFailure.getAttribute('aria-expanded'),
    'false',
    'Opening a file does not toggle tool details',
  );
  assert.ok(await page.getByRole('tab', { name: 'a.txt', exact: true }).isVisible());
  const tabs = await page.locator('.workspace-tab-list [role=tab]').count();
  await fileLink.click();
  assert.equal(
    await page.locator('.workspace-tab-list [role=tab]').count(),
    tabs,
    'Repeated file targets reuse Explorer',
  );
  await readFailure.click();
  await reads.getByText('Historical read output', { exact: true }).waitFor();
  await reads.getByRole('alert').getByText('File does not exist', { exact: true }).waitFor();
  await page.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (value) => {
          window.toolCopy = value;
        },
      },
    }),
  );
  await reads.locator('[data-call="read-a"]').getByRole('button', { name: '复制结果', exact: true }).click();
  assert.equal(await page.evaluate(() => window.toolCopy), 'Historical read output');
  await readFailure.click();
  await reads.locator('.tool-card-body').waitFor({ state: 'hidden' });

  for (const name of ['bash', 'grep', 'glob']) {
    assert.equal(
      await header(name).getByRole('link').count(),
      0,
      'Ordinary tool parameters remain plain text',
    );
    const block = header(name).locator('.tool-block');
    const box = await block.boundingBox();
    const row = await header(name).boundingBox();
    if (row.x + row.width - (box.x + box.width) > 12) {
      await page.mouse.click(box.x + box.width + 8, box.y + box.height / 2);
      assert.equal(
        await tool(name).locator('.tool-card-body').isVisible(),
        false,
        'Blank space beside a tool does not expand it',
      );
    }
    await block.click();
    if (name === 'grep') {
      assert.match(
        await tool(name).locator('.tool-input pre').innerText(),
        /"include": "\*\.txt"/,
        'The full include argument remains available in the expanded input',
      );
    }
    const output = tool(name).locator('.tool-output pre');
    await output.waitFor();
    assert.equal(
      await output.textContent(),
      tools.find((tool) => tool.name === name).result.text,
      'Ordinary outputs retain their original formatting',
    );
    assert.equal(
      await tool(name).getByRole('link').count(),
      0,
      'Ordinary outputs have no file or line navigation',
    );
    await output.click();
    assert.equal(
      await page.locator('.workspace-tab-list [role=tab]').count(),
      tabs,
      'Clicking plain output does not open a resource panel',
    );
    await tool(name).getByRole('button', { name: '复制结果', exact: true }).click();
    assert.equal(
      await page.evaluate(() => window.toolCopy),
      tools.find((tool) => tool.name === name).result.text,
    );
    await block.click();
  }
  assert.equal(await page.getByText('查看修改', { exact: true }).count(), 0);
  assert.equal(
    await header('edit').first().locator('.tool-changes').innerText(),
    '−2 +2',
    'Counts exclude shared context and sum this call only',
  );
  assert.equal(
    await header('edit').last().locator('.tool-changes').innerText(),
    '−1 +1',
    'Later edits have independent counts',
  );
  let gitDiffReads = 0;
  page.on('request', (request) => {
    if (new URL(request.url()).pathname === '/api/workspace/git/diff') gitDiffReads++;
  });
  await header('edit').first().locator('.tool-block').click();
  await page.locator('.diff-view:visible [data-content]').first().waitFor();
  await page
    .locator('.diff-view:visible [data-line-type="change-addition"]')
    .filter({ hasText: 'Updated' })
    .first()
    .waitFor();
  await page
    .locator('.diff-view:visible [data-line-type="change-addition"]')
    .filter({ hasText: 'new tail' })
    .first()
    .waitFor();
  assert.equal(
    await page.locator('.diff-pane:visible .resource-toolbar .diff-summary').getAttribute('aria-label'),
    '新增 2 行，删除 2 行',
  );
  assert.equal(
    await page.locator('.diff-view:visible .diff-summary').count(),
    0,
    'Diff counts belong to the title toolbar',
  );
  assert.equal(
    await tool('edit').first().locator('.tool-card-body').count(),
    0,
    'Clicking an edit path does not toggle tool details',
  );
  assert.equal(
    await page.locator('.diff-view:visible').getByText('Latest edit only', { exact: true }).count(),
    0,
  );
  const firstDiff = await page.locator('.diff-view:visible').elementHandle();
  await header('edit').last().locator('.tool-block').click();
  await page
    .locator('.diff-view:visible [data-line-type="change-addition"]')
    .filter({ hasText: 'Latest edit only' })
    .first()
    .waitFor();
  assert.equal(
    await page.locator('.diff-pane:visible .resource-toolbar .diff-summary').getAttribute('aria-label'),
    '新增 1 行，删除 1 行',
    'Each edit title shows its own counts',
  );
  assert.equal(
    await page.locator('.diff-view:visible').getByText('new tail', { exact: true }).count(),
    0,
    'The next edit opens only its own replacements',
  );
  assert.equal(gitDiffReads, 0, 'Edit previews never read the complete working-tree diff');
  await header('edit').first().locator('.tool-block').click();
  assert.ok(
    await firstDiff.evaluate((node) => node.isConnected && node.offsetParent),
    'Reopening an edit retains its own diff component',
  );
  await header('write').locator('.tool-block').click();
  assert.equal(
    (await page.locator('.source-view:visible [data-content]').first().innerText()).trim(),
    'Other file',
    'Write opens the file instead of a diff',
  );
  assert.equal(
    await tool('write').locator('.tool-card-body').count(),
    0,
    'Opening a written file does not expand tool details',
  );

  const webLink = header('webfetch').first().locator('.tool-block');
  assert.match(await webLink.innerText(), /https:\/\/example\.invalid\/中文\?q=测试%2F/);
  assert.equal(
    await webLink.getAttribute('href'),
    'https://example.invalid/%E4%B8%AD%E6%96%87?q=%E6%B5%8B%E8%AF%95%2F',
  );
  await webLink.click();
  await page.frameLocator('.web-preview:visible').getByRole('heading', { name: 'Tool website' }).waitFor();
  assert.equal(
    await page.locator('.web-preview:visible').getAttribute('src'),
    await webLink.getAttribute('href'),
    'Readable URL labels preserve the original navigation target',
  );
  assert.equal(
    await tool('webfetch').first().locator('button.tool-block').count(),
    0,
    'Web previews open directly without a second disclosure',
  );
  assert.equal(
    await tool('webfetch').last().locator('button.tool-block').count(),
    1,
    'Invalid or failed previews retain error details',
  );
  await header('webfetch').last().locator('.tool-block').click();
  await tool('webfetch').last().getByRole('alert').getByText('Invalid URL', { exact: true }).waitFor();
  await header('webfetch').last().locator('.tool-block').click();

  const fallback = tool('mcp__fixture__query');
  const fallbackHeader = header('mcp__fixture__query').locator('.tool-block');
  const originalHeader = await fallbackHeader.elementHandle();
  await fallbackHeader.focus();
  await page.keyboard.press('Enter');
  await fallback.locator('.tool-output pre').waitFor();
  assert.equal(await fallback.locator('.tool-output pre').innerText(), 'done');
  await fallback.getByRole('button', { name: '复制结果', exact: true }).click();
  assert.equal(await page.evaluate(() => window.toolCopy), 'done');
  assert.match(await fallback.locator('.tool-input pre').innerText(), /"query": "project notes"/);
  assert.deepEqual(
    await fallback
      .locator('.tool-section')
      .evaluateAll((nodes) => nodes.map((node) => node.getAttribute('aria-label'))),
    ['输入', '输出'],
  );
  const inputBox = await fallback.locator('.tool-input').boundingBox();
  const outputBox = await fallback.locator('.tool-output').boundingBox();
  assert.ok(
    inputBox.y + inputBox.height <= outputBox.y,
    'Input stays above output without a nested disclosure',
  );
  await fallback.getByRole('button', { name: '复制参数', exact: true }).click();
  assert.deepEqual(JSON.parse(await page.evaluate(() => window.toolCopy)), {
    query: 'project notes',
    limit: 3,
  });
  const body = await fallback.locator('.tool-card-body').elementHandle();
  await fallback.locator('.tool-input pre').evaluate((node) => (window.toolInputNode = node));
  await fallbackHeader.focus();
  await page.keyboard.press('Space');
  await fallback.locator('.tool-card-body').waitFor({ state: 'hidden' });
  await page.keyboard.press('Enter');
  await fallback.locator('.tool-card-body').waitFor();
  assert.ok(
    await body.evaluate((node) => node.isConnected && node.querySelector('.tool-input pre') === window.toolInputNode),
    'Closing and reopening tool details preserves their body and content nodes',
  );
  await page.keyboard.press('Space');
  assert.ok(
    await originalHeader.evaluate((node) => node.isConnected && node === document.activeElement),
    'Collapsing an unknown tool preserves its header and keyboard focus',
  );
  await header('bash').locator('.tool-block').focus();
  await page.keyboard.press('Enter');
  await tool('bash').getByText('hello', { exact: true }).waitFor();
  await page.keyboard.press('Enter');

  const tail = page.locator('#message-output-entry .tool-card[data-tool="read"]').last();
  assert.equal(await tail.locator('.tool-card-header button.tool-name').count(), 0);
  await tail.locator('.tool-card-header').evaluate((node) => (window.readHeader = node));
  fixture.message.parts.push(toolPart(read('next')));
  fixture.emit(fixture.message);
  await page.waitForFunction(
    () =>
      document.querySelectorAll('#message-output-entry .tool-card[data-tool="read"] .tool-files .tool-file')
        .length === 4,
  );
  assert.equal(await tool('read').count(), 2, 'Adjacent tool Parts aggregate within their Message');
  assert.ok(await tail.evaluate((node) => node.querySelector('.tool-card-header') === window.readHeader));
  fixture.message.parts.push(textPart('boundary', 'Next task'), toolPart(read('separate')));
  fixture.emit(fixture.message);
  await page.getByText('Next task', { exact: true }).waitFor();
  assert.equal(await tool('read').count(), 3);
  fixture.emit(
    makeMessage(
      'live',
      'render-session',
      [
        {
          id: 'live-tool',
          body: {
            kind: 'tool',
            call_id: 'live-call',
            name: 'bash',
            progress: { kind: 'running', input: { command: 'cargo check --workspace' } },
          },
        },
      ],
      { parent_id: 'output-entry', execution: { kind: 'running', started_at: '', usage: zeroUsage } },
    ),
  );
  const live = page.locator('#message-live .tool-card');
  await live.getByText('cargo check --workspace', { exact: true }).waitFor();
  assert.equal(await live.getByRole('status', { name: 'Bash，执行中', exact: true }).count(), 1);
  assert.equal(await live.locator('.tool-card-header svg').count(), 0);
  await live.locator('.tool-block').click();
  await live.locator('.tool-input pre').waitFor();
  assert.match(await live.locator('.tool-input pre').innerText(), /cargo check --workspace/);
  assert.equal(
    await live.locator('.tool-output').count(),
    0,
    'A running tool shows its input before output is available',
  );
  await live.locator('.tool-block').click();
  const longRunningPath = `tool-fixture/${'long-running-read-'.repeat(10)}.txt`;
  const liveRead = makeMessage(
    'live-read',
    'render-session',
    [
      {
        id: 'live-read',
        body: {
          kind: 'tool',
          call_id: 'live-read',
          name: 'read',
          progress: { kind: 'running', input: { path: longRunningPath } },
        },
      },
    ],
    { parent_id: 'output-entry', execution: { kind: 'running', started_at: '', usage: zeroUsage } },
  );
  fixture.emit(liveRead);
  const finishing = page.locator('#message-live-read .tool-card');
  assert.equal(
    await finishing.locator('.tool-file-label').getAttribute('title'),
    longRunningPath,
    'A long running singleton exposes its full path',
  );
  await finishing.locator('.tool-block').click();
  await finishing.locator('.tool-input pre').waitFor();
  liveRead.parts = [toolPart(read('live-read'))];
  liveRead.execution = {
    kind: 'finished',
    started_at: '',
    finished_at: '',
    usage: zeroUsage,
    result: { kind: 'stopped', reason: 'end_turn' },
  };
  fixture.emit(liveRead);
  await finishing.locator('.tool-card-body').waitFor({ state: 'detached' });
  assert.equal(
    await finishing.locator('a.tool-block').count(),
    1,
    'A finished read opens its file instead of retaining the running disclosure',
  );
  fixture.emit(fixture.message);

  await mkdir('../tmp/ui-review', { recursive: true });
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const width of [1440, 375, 320]) {
      await page.setViewportSize({ width, height: 1100 });
      // Let resize observers and floating controls finish layout before measuring the new viewport.
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      const rows = await page.locator('.tool-card > .tool-card-header').evaluateAll((nodes) =>
        nodes.map((node) => {
          return {
            tool: node.parentElement.dataset.tool,
            height: node.getBoundingClientRect().height,
            line: parseFloat(getComputedStyle(node).lineHeight),
          };
        }),
      );
      assert.ok(
        rows
          .filter((row) => row.tool !== 'read')
          .every((row) => row.height <= Math.max(row.line + 6, width <= 1050 ? 50 : 34)),
        `Tool headers remain compact single rows: ${JSON.stringify(rows)}`,
      );
      assert.ok(
        await page.locator('.tool-files .tool-file-label').evaluateAll((nodes) =>
          nodes.every((node) => {
            const style = getComputedStyle(node);
            return (
              style.whiteSpace === 'nowrap' &&
              node.getBoundingClientRect().height <= parseFloat(style.lineHeight) + 4
            );
          }),
        ),
        'Grouped read paths stay on one line while the list wraps',
      );
      const command = header('bash').first().locator('.tool-preview .tool-hint');
      assert.equal(
        await command.locator('..').getAttribute('title'),
        tools.find((tool) => tool.id === 'bash').arguments.command,
        'Truncated commands retain their complete hover text',
      );
      assert.ok(
        await command
          .locator('..')
          .evaluate(
            (node) =>
              node.scrollWidth > node.clientWidth ||
              node.querySelector('.tool-hint').scrollWidth > node.querySelector('.tool-hint').clientWidth,
          ),
        'Long commands are truncated within the available width',
      );
      const editLayout = await header('edit')
        .first()
        .locator('.tool-summary-text')
        .evaluate((node) => {
          const hint = node.querySelector('.tool-hint').getBoundingClientRect();
          const changes = node.querySelector('.tool-changes').getBoundingClientRect();
          const style = getComputedStyle(node);
          return {
            hint: { right: hint.right, top: hint.top, bottom: hint.bottom },
            changes: { left: changes.left, top: changes.top, bottom: changes.bottom },
            clipped: node.scrollWidth > node.clientWidth,
            overflow: style.overflow,
            mask: style.maskImage,
          };
        });
      assert.ok(
        editLayout.hint.right <= editLayout.changes.left + 1 &&
          editLayout.changes.top < editLayout.hint.bottom &&
          editLayout.hint.top < editLayout.changes.bottom,
        'Edit path and counts flow consecutively on one line without overlap',
      );
      assert.ok(
        editLayout.clipped && editLayout.overflow === 'hidden' && editLayout.mask !== 'none',
        'Long edit summary clips and fades as a whole',
      );
      assert.ok(
        await header('edit')
          .first()
          .locator('.tool-changes')
          .evaluate((node) => {
            const own = getComputedStyle(node),
              parent = getComputedStyle(node.parentElement);
            return own.fontFamily === parent.fontFamily && own.color === parent.color;
          }),
        'Edit counts retain the default tool description font and color',
      );
      await page.locator('#conversation').evaluate((node) => {
        node.scrollTop = 0;
      });
      await page.screenshot({ path: `../tmp/ui-review/tools-${theme}-${width}.png` });
      await fallbackHeader.click();
      await fallback.locator('.tool-output pre').waitFor();
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
        false,
        'Expanded tool content does not overflow narrow screens',
      );
      await fallback.screenshot({ path: `../tmp/ui-review/tool-expanded-${theme}-${width}.png` });
      await fallbackHeader.click();
      await fallback.locator('.tool-card-body').waitFor({ state: 'hidden' });
      if (width === 375) {
        const mobileLink = tool('read')
          .first()
          .getByRole('link', { name: 'tool-fixture/a.txt:10–12', exact: true });
        const box = await mobileLink.boundingBox();
        assert.ok(box.height >= 44, 'Phone tool links keep a finger-sized target');
        await mobileLink.click();
        await page.locator('.drawer-agents .source-view:visible [data-content]').first().waitFor();
        await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
      }
    }
    await page.setViewportSize({ width: 1440, height: 1100 });
  }
  assert.deepEqual(errors, []);
  console.log(
    'Tool previews, adjacent reads, file/line/diff/web interactions, copy, keyboard controls, stable grouping, themes and mobile pass',
  );
} finally {
  await browser.close();
}
