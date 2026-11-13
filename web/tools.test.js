import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import {
  mockConversation,
  waitForApp,
  expandProcesses,
  toolPart,
  toolPreview,
  rpcCall,
} from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory?.startsWith('/tmp/'), 'Use an isolated browser fixture');
await mkdir(`${directory}/tool-fixture`, { recursive: true });
await writeFile(`${directory}/tool-fixture/a.txt`, 'Current file, not historical output\n');
await rpcCall(base, 'project/create', { directory });
const ok = (text) => ({ kind: 'ok', text, attachments: [] });
const call = (id, name, args, result = ok(`output ${id}`), preview) => ({
  id,
  name,
  input: args,
  result,
  preview,
});
const longPath = `tool-fixture/${'very-long-path-'.repeat(12)}.rs`;
const tools = [
  call(
    'read',
    'read',
    { path: 'tool-fixture/a.txt', offset: 10, limit: 3 },
    ok('Historical read output'),
    toolPreview('tool-fixture/a.txt', {
      kind: 'file',
      path: 'tool-fixture/a.txt',
      line: 10,
      limit: 3,
      read: true,
    }),
  ),
  call(
    'failed-read',
    'read',
    { path: 'missing.txt' },
    { kind: 'error', error: 'File does not exist' },
    toolPreview('missing.txt', { kind: 'file', path: 'missing.txt', line: null, limit: null, read: true }),
  ),
  call('bash', 'bash', { command: 'printf hello', cwd: 'web' }, undefined, toolPreview('printf hello')),
  call(
    'grep',
    'grep',
    { pattern: 'hello', path: '.', include: '*.rs' },
    undefined,
    toolPreview('hello · *.rs'),
  ),
  call('glob', 'glob', { pattern: '**/*.rs', path: '.' }, undefined, toolPreview('**/*.rs')),
  call(
    'edit',
    'edit',
    { path: longPath, edits: [{ oldText: 'context\nold\nend\n', newText: 'context\nnew\nextra\nend\n' }] },
    ok('edited'),
    {
      description: longPath.slice(0, 160),
      resource: { kind: 'edit', path: longPath },
      changes: { additions: 2, deletions: 1 },
    },
  ),
  call(
    'write',
    'write',
    { path: 'tool-fixture/a.txt', content: 'New content' },
    undefined,
    toolPreview('tool-fixture/a.txt', {
      kind: 'file',
      path: 'tool-fixture/a.txt',
      line: null,
      limit: null,
      read: false,
    }),
  ),
  call(
    'web',
    'webfetch',
    { url: 'https://example.invalid/%E4%B8%AD%E6%96%87' },
    ok('# Retrieved page'),
    toolPreview('https://example.invalid/%E4%B8%AD%E6%96%87', {
      kind: 'url',
      url: 'https://example.invalid/%E4%B8%AD%E6%96%87',
    }),
  ),
  call(
    'unsafe',
    'webfetch',
    { url: 'javascript:alert(1)' },
    { kind: 'error', error: 'Invalid URL' },
    toolPreview('javascript:alert(1)'),
  ),
  call(
    'mcp',
    'mcp__fixture__query',
    { query: 'project notes', large: 'private '.repeat(200000) },
    undefined,
    toolPreview('query: project notes'),
  ),
];
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
try {
  for (const [width, height] of [
    [1440, 960],
    [375, 812],
    [320, 568],
    [812, 375],
  ])
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const fixture = await mockConversation(page, 'Unified tool details', { directory, tools });
      await page.goto(base);
      await waitForApp(page);
      await expandProcesses(page);
      await frames(page);
      const reads = () =>
        fixture.sockets.calls.filter((c) => ['session/toolInput', 'session/toolResult'].includes(c.method));
      assert.equal(reads().length, 0, 'Collapsed cards never fetch arguments or output');
      assert.equal(await page.locator('.tool-card-header svg').count(), 0, 'No independent detail arrows');
      await page.screenshot({ path: `/tmp/ash-tool-preview-${width}-${colorScheme}.png` });
      const read = page.locator('.tool-card[data-tool="read"]');
      assert.equal(await read.count(), 1, 'Adjacent reads share a card');
      assert.match(await read.locator('.tool-hint').first().textContent(), /a.txt:10–12/);
      await read.locator('button.tool-file').first().click();
      await read
        .locator('.tool-result[data-call="read"] .tool-output')
        .getByText('Historical read output', { exact: true })
        .waitFor({ state: 'attached' });
      assert.equal(
        await page.locator('.source-view:visible').count(),
        0,
        'A Read filename opens its call detail, not the workspace file',
      );
      assert.ok(reads().some((c) => c.method === 'session/toolInput'));
      assert.ok(reads().some((c) => c.method === 'session/toolResult'));
      await read.locator('button.tool-file').nth(1).click();
      await read
        .locator('.tool-result[data-call="failed-read"] .tool-error')
        .getByText('File does not exist', { exact: true })
        .waitFor({ state: 'attached' });
      assert.equal(await read.locator('.tool-result').count(), 1, 'Only the chosen call is displayed');
      const count = reads().length;
      const toggle = read.getByRole('button', { name: 'Read，1 次工具调用失败', exact: true });
      await toggle.focus();
      await page.keyboard.press('Space');
      assert.equal(await toggle.getAttribute('aria-expanded'), 'false');
      await page.keyboard.press('Enter');
      assert.ok(await toggle.evaluate((node) => node === document.activeElement));
      await read
        .locator('.tool-result[data-call="failed-read"] .tool-error')
        .getByText('File does not exist', { exact: true })
        .waitFor({ state: 'attached' });
      assert.equal(reads().length, count, 'Reopening reuses input and result cache');
      await read.locator('button.tool-name').click();

      const edit = page.locator('.tool-card[data-tool="edit"]');
      assert.equal(await edit.locator('.tool-changes').textContent(), ' −1 +2');
      assert.ok(
        await edit
          .locator('.tool-changes')
          .evaluate(
            (node) =>
              node.getBoundingClientRect().right <=
              node.closest('.tool-card-header').getBoundingClientRect().right + 1,
          ),
        'Edit statistics remain visible beside a long truncated path',
      );
      const before = reads().length;
      await edit.locator('button.tool-file').click();
      await page.locator('.diff-view:visible [data-content]').first().waitFor();
      if (width <= 1050) await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
      assert.equal(reads().length, before + 1, 'Opening a historical edit fetches only its parameters');
      assert.equal(reads().at(-1).method, 'session/toolInput');
      await edit.locator('button.tool-name').click();
      await edit.getByText('edited', { exact: true }).waitFor({ state: 'attached' });
      assert.match(await edit.locator('.tool-input pre').textContent(), /oldText/);
      await edit.locator('button.tool-name').click();

      const web = page.locator('.tool-card[data-tool="webfetch"]').first();
      assert.match(await web.locator('a').textContent(), /中文/);
      await web.locator('button.tool-name').click();
      await web.locator('.tool-result').scrollIntoViewIfNeeded();
      await web.locator('.tool-output .markdown').waitFor({ state: 'attached' });
      assert.match(await web.locator('.tool-output .markdown').textContent(), /Retrieved page/);
      await web.locator('button.tool-name').click();
      assert.equal(
        await page.locator('.tool-card[data-tool="webfetch"]').last().locator('a').count(),
        0,
        'Invalid URLs are not clickable',
      );
      const generic = page.locator('.tool-card[data-tool="mcp__fixture__query"]');
      assert.ok((await generic.locator('.tool-hint').textContent()).length <= 160);
      await generic.locator('button.tool-name').click();
      await generic.getByText('output mcp', { exact: true }).waitFor({ state: 'attached' });
      assert.ok(
        (await generic.locator('.tool-input pre').textContent()).length > 1000000,
        'Expanded input remains complete',
      );
      await page.evaluate(() =>
        Object.defineProperty(navigator, 'clipboard', {
          configurable: true,
          value: { writeText: async (text) => (window.copiedTool = text) },
        }),
      );
      await generic.getByRole('button', { name: '复制参数', exact: true }).click();
      assert.equal(await page.evaluate(() => window.copiedTool), JSON.stringify(tools.at(-1).input, null, 2));
      await generic.getByRole('button', { name: '复制结果', exact: true }).click();
      assert.equal(await page.evaluate(() => window.copiedTool), 'output mcp');
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
        false,
        'Tools fit narrow screens',
      );
      assert.deepEqual(errors, []);
      await page.close();
    }
  // A grouped disclosure loads visible rows, rather than downloading the whole group.
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const many = Array.from({ length: 80 }, (_, i) =>
    call(
      `read-${i}`,
      'read',
      { path: `tool-fixture/${i}.txt` },
      undefined,
      toolPreview(`tool-fixture/${i}.txt`, {
        kind: 'file',
        path: `tool-fixture/${i}.txt`,
        line: null,
        limit: null,
        read: true,
      }),
    ),
  );
  const fixture = await mockConversation(page, 'Many reads', { directory, tools: many });
  await page.goto(base);
  await waitForApp(page);
  await expandProcesses(page);
  await page.getByRole('button', { name: '更早的步骤', exact: true }).click();
  await page.waitForFunction(() => document.querySelectorAll('.tool-card-header .tool-hint').length === 80);
  const group = page.locator('.tool-card[data-tool="read"]');
  const first = await group.locator('button.tool-file').first().elementHandle();
  await first.focus();
  fixture.message.parts.push(
    toolPart(
      call(
        'late-read',
        'read',
        { path: 'missing.txt' },
        { kind: 'error', error: 'Late read failed' },
        toolPreview('missing.txt', {
          kind: 'file',
          path: 'missing.txt',
          line: null,
          limit: null,
          read: true,
        }),
      ),
    ),
  );
  fixture.emit(fixture.message);
  await page.waitForFunction(() => document.querySelectorAll('.tool-card-header .tool-hint').length === 81);
  assert.ok(
    await first.evaluate((node) => node.isConnected && node === document.activeElement),
    'Appending reads retains the focused existing link',
  );
  await group.locator('button.tool-name').click();
  await group.locator('.tool-result').first().scrollIntoViewIfNeeded();
  await group
    .locator('.tool-result')
    .first()
    .getByText('output read-0', { exact: true })
    .waitFor({ state: 'attached' });
  await frames(page);
  let reads = fixture.sockets.calls.filter((c) => c.method === 'session/toolResult');
  assert.equal(reads.length, 1, 'Only the chosen read call loads its result');
  const bottom = group.getByRole('group', { name: 'missing.txt', exact: true });
  await group.locator('button.tool-file').last().click();
  await bottom.getByText('Late read failed', { exact: true }).waitFor({ state: 'attached' });
  assert.equal(await group.locator('.tool-result').count(), 1, 'Switching files displays one call');
  await page.close();
  console.log(
    'Unified tool preview, input/result demand, resources, copies, grouping and layout passed (1440/375/320/812, light/dark)',
  );
} finally {
  await browser.close();
}
