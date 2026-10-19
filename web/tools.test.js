import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { mockConversation, waitForApp, rpcCall, setTheme } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory?.startsWith('/tmp/'), 'Use an isolated browser fixture');
await mkdir(`${directory}/tool-fixture`, { recursive: true });
await writeFile(`${directory}/tool-fixture/a.txt`, Array.from({ length: 40 }, (_, i) => `Line ${i + 1}`).join('\n'));
await writeFile(`${directory}/tool-fixture/b.txt`, 'Other file\n');
await rpcCall(base, 'project/create', { directory });
const ok = text => ({ kind: 'ok', text, attachments: [], messages: [] });
const call = (id, name, args, result = ok('done')) => ({ id, name, arguments: args, result });
const read = id => call(id, 'read', { path: 'tool-fixture/b.txt' }, ok('Other file'));
const tools = [
  call('read-a', 'read', { path: `${directory}/tool-fixture/a.txt`, offset: 10, limit: 3 }, ok('Historical read output')),
  call('read-missing', 'read', { path: '../missing.txt' }, { kind: 'error', error: 'File does not exist' }),
  call('bash', 'bash', { command: 'printf "hello" && git status --short\n' + 'long argument '.repeat(30) + 'unbroken-argument-'.repeat(8), cwd: 'tool-fixture' }, ok('hello')),
  call('grep', 'grep', { pattern: 'Line (10|20)', path: 'tool-fixture', include: '*.txt' }, ok('Found 2 matching lines\n\ntool-fixture/a.txt:\n  Line 10: Line 10\n  Line 20: Line 20')),
  call('glob', 'glob', { pattern: '**/*.txt', path: 'tool-fixture' }, ok('Found 2 files\ntool-fixture/a.txt\ntool-fixture/b.txt')),
  call('edit', 'edit', { path: `${directory}/tool-fixture/b.txt`, edits: [{ oldText: 'context\nOther\nend\n', newText: 'context\nUpdated\nend\n' }, { oldText: 'old tail', newText: 'new tail' }] }),
  call('edit-again', 'edit', { path: 'tool-fixture/b.txt', edits: [{ oldText: 'Updated', newText: 'Latest edit only' }] }),
  call('write', 'write', { path: 'tool-fixture/b.txt', content: 'New content' }),
  call('web', 'webfetch', { url: 'https://example.invalid/%E4%B8%AD%E6%96%87?q=%E6%B5%8B%E8%AF%95%2F' }, ok('# Retrieved page\n\n[Reference](https://example.invalid/reference)')),
  call('unknown', 'mcp__fixture__query', { query: 'project notes', limit: 3 }),
  call('unsafe', 'webfetch', { url: 'javascript:alert(1)' }, { kind: 'error', error: 'Invalid URL' }),
  read('tail'),
];
const browser = await chromium.launch({ executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox'] });
const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
const errors = [];
page.on('pageerror', e => errors.push(e.message));
async function checkReadContinuity() {
  const readsPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  readsPage.on('pageerror', e => errors.push(e.message));
  const many = Array.from({ length: 20 }, (_, index) => call(`many-${index}`, 'read', { path: `tool-fixture/many-${index}.txt` }));
  await Promise.all(many.map((tool, index) => writeFile(`${directory}/${tool.arguments.path}`, `Read target ${index}\n`)));
  const fixture = await mockConversation(readsPage, 'Inspect many files.', { directory, tools: many });
  await readsPage.goto(base); await waitForApp(readsPage);
  const group = readsPage.locator('.tool-card');
  const originalGroup = await group.elementHandle();
  const originalHeader = await group.locator('.tool-card-header').elementHandle();
  const first = group.locator('.tool-card-header a').first();
  await first.focus();
  const originalLink = await first.elementHandle();
  await first.evaluate(node => {
    window.readLinkRemoved = false;
    const observer = new MutationObserver(records => {
      if (records.some(record => [...record.removedNodes].some(removed => removed.contains(node)))) window.readLinkRemoved = true;
    });
    observer.observe(document.querySelector('#conversation'), { childList: true, subtree: true });
    window.readObserver = observer;
  });
  const entry = { id: 'many-error', session_id: 'render-session', created_at: '', discarded_at: null, body: {
    kind: 'output', turn_id: 'render-turn', history_seq: '3', items: [{ kind: 'tool_call', call: call('many-error', 'read', { path: 'tool-fixture/missing.txt' }, { kind: 'error', error: 'Read failed after successful calls' }) }],
  } };
  for (const socket of fixture.sockets) socket.send(JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: '3', event: { kind: 'entry', entry } } }));
  await readsPage.locator('.tool-card.failed').waitFor();
  assert.ok(await originalGroup.evaluate(node => node.isConnected), 'Appending a failed read retains the existing group');
  assert.ok(await originalHeader.evaluate(node => node.isConnected), 'Appending a failed read retains the existing header');
  assert.ok(await originalLink.evaluate(node => node.isConnected && node === document.activeElement), 'Appending a failed read preserves the focused file link');
  assert.equal(await readsPage.evaluate(() => { window.readObserver.disconnect(); return window.readLinkRemoved; }), false, 'The focused link is never removed during the update');
  const disclosure = group.locator('button.tool-name');
  assert.equal(await disclosure.getAttribute('aria-label'), 'Read，1 次工具调用失败');
  await disclosure.focus(); await readsPage.keyboard.press('Enter');
  await group.getByRole('alert').getByText('Read failed after successful calls', { exact: true }).waitFor();
  await readsPage.keyboard.press('Space');
  await group.locator('.tool-card-body').waitFor({ state: 'detached' });
  assert.ok(await disclosure.evaluate(node => node === document.activeElement), 'Toggling error details retains keyboard focus');
  for (const theme of ['light', 'dark']) {
    await readsPage.setViewportSize({ width: 1440, height: 960 }); await setTheme(readsPage, theme);
    await readsPage.waitForFunction(() => document.activeElement.id === 'show-settings');
    for (const width of [1440, 375, 320]) {
      await readsPage.setViewportSize({ width, height: 812 });
      const links = group.locator('.tool-card-header a');
      const boxes = await links.evaluateAll(nodes => nodes.map(node => { const box = node.getBoundingClientRect(); return { left: box.left, right: box.right, width: box.width, height: box.height }; }));
      assert.ok(boxes.every((box, index) => !index || box.left >= boxes[index - 1].right), 'Read link hit areas never overlap');
      if (width <= 1050) assert.ok(boxes.every(box => box.width >= 44 && box.height >= 44), 'Every read link keeps a full touch target');
      await links.first().focus();
      for (const link of await links.all()) {
        assert.ok(await link.evaluate(node => {
          const box = node.getBoundingClientRect(), viewport = node.closest('.tool-files').getBoundingClientRect();
          return node === document.activeElement && box.right > viewport.left && box.left < viewport.right;
        }), 'Tab navigation keeps every read link visible in the scroll area');
        await link.scrollIntoViewIfNeeded();
        assert.ok(await link.evaluate(node => {
          const box = node.getBoundingClientRect();
          return node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2));
        }), 'Every read link has its own reachable click target');
        await readsPage.keyboard.press('Tab');
      }
      for (const index of [0, 19]) {
        await links.nth(index).scrollIntoViewIfNeeded(); const box = await links.nth(index).boundingBox();
        await readsPage.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
        await readsPage.locator('.source-view:visible [data-content]').filter({ hasText: `Read target ${index}` }).first().waitFor();
        assert.equal(await disclosure.getAttribute('aria-expanded'), 'false', 'Opening a file does not expand tool details');
        if (width <= 1050) await readsPage.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
      }
      await group.locator('.tool-files').evaluate(node => node.scrollLeft = 0);
      await group.locator('.tool-files').hover(); await readsPage.mouse.wheel(400, 0);
      await readsPage.waitForFunction(() => document.querySelector('.tool-files').scrollLeft > 0);
      await group.locator('.tool-files').evaluate(node => node.scrollLeft = 0);
      await readsPage.screenshot({ path: `../tmp/ui-review/read-group-${theme}-${width}.png` });
    }
  }
  await readsPage.close();
}
try {
  await mkdir('../tmp/ui-review', { recursive: true });
  await checkReadContinuity();
  const fixture = await mockConversation(page, 'Inspect the project.', { directory, tools });
  await page.route('https://example.invalid/**', route => route.fulfill({ contentType: 'text/html', body: '<h1>Tool website</h1>' }));
  await page.goto(base);
  await waitForApp(page);
  const tool = name => page.locator(`.tool-card[data-tool="${name}"]`);
  const header = name => tool(name).locator(':scope > .tool-card-header');
  assert.equal(await header('bash').locator('svg, button:not(.tool-name)').count(), 0, 'Default tool headers stay plain without trailing controls');
  for (const name of ['edit', 'write']) {
    assert.equal(await tool(name).locator('.tool-card-header button.tool-name').count(), 0, 'Tools with a resource target do not expand');
    assert.equal(await header(name).locator('.tool-disclosure').count(), 0);
    await header(name).first().locator('.tool-name').click();
    assert.equal(await tool(name).locator('.tool-card-body').count(), 0);
  }
  assert.match(await header('bash').innerText(), /printf "hello" && git status --short/);
  assert.match(await header('grep').innerText(), /Line \(10\|20\)/);
  assert.match(await header('grep').innerText(), /\*\.txt/);
  assert.match(await header('mcp__fixture__query').innerText(), /query: project notes/);
  assert.equal(await tool('read').count(), 2, 'Adjacent reads share one row');
  const reads = tool('read').first();
  assert.equal(await reads.locator('.tool-card-header a').count(), 2);
  const readFailure = reads.locator('.tool-card-header .tool-name');
  assert.equal(await readFailure.getAttribute('aria-label'), 'Read，1 次工具调用失败', 'Grouped reads retain an accessible failure description');
  assert.equal(await reads.locator('.tool-card-header svg').count(), 0, 'Failed tool headers stay plain without an icon');
  assert.doesNotMatch(await reads.locator('.tool-card-header').innerText(), /失败/);
  assert.equal(await header('bash').getByRole('img').count(), 0, 'Successful tools have no failure indicator');
  assert.equal(await header('webfetch').last().locator('a').count(), 0, 'Non-HTTP URLs stay inert');

  const fileLink = reads.getByRole('link', { name: 'tool-fixture/a.txt:10–12', exact: true });
  assert.equal(new URL(await fileLink.getAttribute('href'), base).searchParams.get('path'), `${directory}/tool-fixture/a.txt`, 'Relative labels retain the original read target');
  const outsidePath = `${directory.slice(0, directory.lastIndexOf('/'))}/missing.txt`;
  const outsideLink = reads.getByRole('link', { name: outsidePath, exact: true });
  assert.equal(new URL(await outsideLink.getAttribute('href'), base).searchParams.get('path'), '../missing.txt', 'Outside labels are absolute while navigation retains the original path');
  await fileLink.click();
  await page.locator('.source-view:visible [data-content]').first().waitFor();
  assert.equal(await readFailure.getAttribute('aria-expanded'), 'false', 'Opening a file does not toggle tool details');
  assert.ok(await page.getByRole('tab', { name: 'a.txt', exact: true }).isVisible());
  const tabs = await page.locator('.workspace-tab-list [role=tab]').count();
  await fileLink.click();
  assert.equal(await page.locator('.workspace-tab-list [role=tab]').count(), tabs, 'Repeated file targets reuse Explorer');
  await readFailure.click();
  await reads.getByText('Historical read output', { exact: true }).waitFor();
  await reads.getByRole('alert').getByText('File does not exist', { exact: true }).waitFor();
  await page.evaluate(() => Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async value => { window.toolCopy = value; } } }));
  await reads.locator('[data-call="read-a"]').getByRole('button', { name: '复制结果', exact: true }).click();
  assert.equal(await page.evaluate(() => window.toolCopy), 'Historical read output');
  await reads.locator('.tool-card-header .tool-name').click();

  for (const name of ['bash', 'grep', 'glob']) {
    assert.equal(await header(name).getByRole('link').count(), 0, 'Ordinary tool parameters remain plain text');
    await header(name).locator('.tool-name').click();
    const output = tool(name).locator('.tool-output pre');
    await output.waitFor();
    assert.equal(await output.textContent(), tools.find(tool => tool.name === name).result.text, 'Ordinary outputs retain their original formatting');
    assert.equal(await tool(name).getByRole('link').count(), 0, 'Ordinary outputs have no file or line navigation');
    await output.click();
    assert.equal(await page.locator('.workspace-tab-list [role=tab]').count(), tabs, 'Clicking plain output does not open a resource panel');
    await tool(name).getByRole('button', { name: '复制结果', exact: true }).click();
    assert.equal(await page.evaluate(() => window.toolCopy), tools.find(tool => tool.name === name).result.text);
    await header(name).locator('.tool-name').click();
  }
  assert.equal(await page.getByText('查看修改', { exact: true }).count(), 0);
  assert.equal(await header('edit').first().locator('.tool-changes').innerText(), '−2 +2', 'Counts exclude shared context and sum this call only');
  assert.equal(await header('edit').last().locator('.tool-changes').innerText(), '−1 +1', 'Later edits have independent counts');
  let gitDiffReads = 0;
  page.on('request', request => { if (new URL(request.url()).pathname === '/api/workspace/git/diff') gitDiffReads++; });
  await header('edit').first().getByRole('button', { name: 'tool-fixture/b.txt', exact: true }).click();
  await page.locator('.diff-view:visible [data-content]').first().waitFor();
  await page.locator('.diff-view:visible [data-line-type="change-addition"]').filter({ hasText: 'Updated' }).first().waitFor();
  await page.locator('.diff-view:visible [data-line-type="change-addition"]').filter({ hasText: 'new tail' }).first().waitFor();
  assert.equal(await page.locator('.diff-pane:visible .resource-toolbar .diff-summary').getAttribute('aria-label'), '新增 2 行，删除 2 行');
  assert.equal(await page.locator('.diff-view:visible .diff-summary').count(), 0, 'Diff counts belong to the title toolbar');
  assert.equal(await tool('edit').first().locator('.tool-card-body').count(), 0, 'Clicking an edit path does not toggle tool details');
  assert.equal(await page.locator('.diff-view:visible').getByText('Latest edit only', { exact: true }).count(), 0);
  const firstDiff = await page.locator('.diff-view:visible').elementHandle();
  await header('edit').last().getByRole('button', { name: 'tool-fixture/b.txt', exact: true }).click();
  await page.locator('.diff-view:visible [data-line-type="change-addition"]').filter({ hasText: 'Latest edit only' }).first().waitFor();
  assert.equal(await page.locator('.diff-pane:visible .resource-toolbar .diff-summary').getAttribute('aria-label'), '新增 1 行，删除 1 行', 'Each edit title shows its own counts');
  assert.equal(await page.locator('.diff-view:visible').getByText('new tail', { exact: true }).count(), 0, 'The next edit opens only its own replacements');
  assert.equal(gitDiffReads, 0, 'Edit previews never read the complete working-tree diff');
  await header('edit').first().getByRole('button', { name: 'tool-fixture/b.txt', exact: true }).click();
  assert.ok(await firstDiff.evaluate(node => node.isConnected && node.offsetParent), 'Reopening an edit retains its own diff component');

  const webLink = header('webfetch').first().getByRole('link', { name: 'https://example.invalid/中文?q=测试%2F', exact: true });
  assert.equal(await webLink.getAttribute('href'), 'https://example.invalid/%E4%B8%AD%E6%96%87?q=%E6%B5%8B%E8%AF%95%2F');
  await webLink.click();
  await page.frameLocator('.web-preview:visible').getByRole('heading', { name: 'Tool website' }).waitFor();
  assert.equal(await page.locator('.web-preview:visible').getAttribute('src'), await webLink.getAttribute('href'), 'Readable URL labels preserve the original navigation target');
  assert.equal(await tool('webfetch').first().locator('.tool-card-header button.tool-name').count(), 0, 'Web previews open directly without a second disclosure');
  assert.equal(await tool('webfetch').last().locator('.tool-card-header button.tool-name').count(), 1, 'Invalid or failed previews retain error details');
  await header('webfetch').last().locator('button.tool-name').click();
  await tool('webfetch').last().getByRole('alert').getByText('Invalid URL', { exact: true }).waitFor();
  await header('webfetch').last().locator('button.tool-name').click();

  const fallback = tool('mcp__fixture__query');
  const fallbackHeader = header('mcp__fixture__query').locator('button.tool-name');
  const originalHeader = await fallbackHeader.elementHandle();
  await fallbackHeader.focus();
  await page.keyboard.press('Enter');
  await fallback.locator('.tool-output pre').waitFor();
  assert.equal(await fallback.locator('.tool-output pre').innerText(), 'done');
  await fallback.getByRole('button', { name: '复制结果', exact: true }).click();
  assert.equal(await page.evaluate(() => window.toolCopy), 'done');
  assert.match(await fallback.locator('.tool-input pre').innerText(), /"query": "project notes"/);
  assert.deepEqual(await fallback.locator('.tool-section').evaluateAll(nodes => nodes.map(node => node.getAttribute('aria-label'))), ['输入', '输出']);
  const inputBox = await fallback.locator('.tool-input').boundingBox();
  const outputBox = await fallback.locator('.tool-output').boundingBox();
  assert.ok(inputBox.y + inputBox.height <= outputBox.y, 'Input stays above output without a nested disclosure');
  await fallback.getByRole('button', { name: '复制参数', exact: true }).click();
  assert.deepEqual(JSON.parse(await page.evaluate(() => window.toolCopy)), { query: 'project notes', limit: 3 });
  await fallbackHeader.focus();
  await page.keyboard.press('Space');
  await fallback.locator('.tool-card-body').waitFor({ state: 'detached' });
  assert.ok(await originalHeader.evaluate(node => node.isConnected && node === document.activeElement), 'Collapsing an unknown tool preserves its header and keyboard focus');
  await header('bash').locator('button.tool-name').focus();
  await page.keyboard.press('Enter');
  await tool('bash').getByText('hello', { exact: true }).waitFor();
  await page.keyboard.press('Enter');

  const emit = event => { for (const socket of fixture.sockets) socket.send(JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: '3', event } })); };
  const outputEntry = (id, seq, items) => ({ id, session_id: 'render-session', created_at: '', discarded_at: null, body: { kind: 'output', turn_id: 'render-turn', history_seq: seq, items } });
  const tail = page.locator('#entry-output-entry .tool-card[data-tool="read"]').last();
  assert.equal(await tail.locator('.tool-card-header button.tool-name').count(), 0, 'Successful reads use file links without a disclosure');
  await tail.locator('.tool-card-header').evaluate(node => { window.readHeader = node; });
  emit({ kind: 'entry', entry: outputEntry('next-read', '3', [{ kind: 'tool_call', call: read('next') }]) });
  await page.waitForFunction(() => document.querySelectorAll('#entry-output-entry .tool-card[data-tool="read"] .tool-read-file').length === 4);
  assert.equal(await tool('read').count(), 2, 'Adjacent reads aggregate across Entries');
  assert.ok(await tail.evaluate(node => node.querySelector('.tool-card-header') === window.readHeader), 'Appending a read preserves the existing header');
  emit({ kind: 'entry', entry: outputEntry('boundary', '4', [{ kind: 'text', text: 'Next task' }, { kind: 'tool_call', call: read('separate') }]) });
  await page.getByText('Next task', { exact: true }).waitFor();
  assert.equal(await tool('read').count(), 3, 'Visible content breaks read aggregation');

  emit({ kind: 'preview', preview: { session_id: 'render-session', turn_id: 'live', entry_id: 'live', text: '', thought: '', truncated: false, tool: { name: 'bash', arguments: { command: 'cargo check --workspace' } } } });
  const live = page.locator('#entry-live .tool-card');
  await live.getByText('cargo check --workspace', { exact: true }).waitFor();
  assert.equal(await live.getByRole('status', { name: '执行中' }).count(), 1);
  assert.equal(await live.locator('.tool-card-header svg, .tool-card-header button:not(.tool-name)').count(), 0);
  await live.locator('.tool-card-header button.tool-name').click();
  await live.locator('.tool-input pre').waitFor();
  assert.match(await live.locator('.tool-input pre').innerText(), /cargo check --workspace/);
  assert.equal(await live.locator('.tool-output').count(), 0, 'A running tool shows its input before output is available');
  await live.locator('.tool-card-header button.tool-name').click();

  await mkdir('../tmp/ui-review', { recursive: true });
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const width of [1440, 375, 320]) {
      await page.setViewportSize({ width, height: 1100 });
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      const rows = await page.locator('.tool-card > .tool-card-header').evaluateAll(nodes => nodes.map(node => {
        return { tool: node.parentElement.dataset.tool, height: node.getBoundingClientRect().height, line: parseFloat(getComputedStyle(node).lineHeight) };
      }));
      assert.ok(rows.every(row => row.height <= Math.max(row.line + 6, width <= 1050 ? 50 : 34)), `Tool headers remain compact single rows: ${JSON.stringify(rows)}`);
      const command = header('bash').first().locator('.tool-command');
      assert.equal(await command.getAttribute('title'), tools.find(tool => tool.id === 'bash').arguments.command, 'Truncated commands retain their complete hover text');
      assert.ok(await command.evaluate(node => node.scrollWidth > node.clientWidth), 'Long commands are truncated within the available width');
      assert.ok(await header('edit').first().locator('.tool-changes').evaluate(node => {
        const own = getComputedStyle(node), parent = getComputedStyle(node.parentElement);
        return own.fontFamily === parent.fontFamily && own.color === parent.color;
      }), 'Edit counts retain the default tool description font and color');
      await page.locator('#conversation').evaluate(node => { node.scrollTop = 0; });
      await page.screenshot({ path: `../tmp/ui-review/tools-${theme}-${width}.png` });
      await fallbackHeader.click();
      await fallback.locator('.tool-output pre').waitFor();
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false, 'Expanded tool content does not overflow narrow screens');
      await fallback.screenshot({ path: `../tmp/ui-review/tool-expanded-${theme}-${width}.png` });
      await fallbackHeader.click();
      await fallback.locator('.tool-card-body').waitFor({ state: 'detached' });
      if (width === 375) {
        const mobileLink = tool('read').first().getByRole('link', { name: 'tool-fixture/a.txt:10–12', exact: true });
        const box = await mobileLink.boundingBox();
        assert.ok(box.height >= 44, 'Touch links have at least a 44px hit area');
        await mobileLink.click();
        await page.locator('.drawer-agents .source-view:visible [data-content]').first().waitFor();
        await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
      }
    }
    await page.setViewportSize({ width: 1440, height: 1100 });
  }
  assert.deepEqual(errors, []);
  console.log('Tool previews, adjacent reads, file/line/diff/web interactions, copy, keyboard controls, stable grouping, themes and mobile pass');
} finally {
  await browser.close();
}
