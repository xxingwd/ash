import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test('flat project and board resource tabs load resources for the selected project', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const project = { id: 'project', directory: '/fixture', name: 'Fixture project', archived: false };
    let socket;
    const requests = [];
    const cursor = `${'a'.repeat(40)}:50`;
    const historyRequests = [];
    const hash = (index) => index.toString(16).padStart(40, '0');
    const commit = (index) => ({
      hash: hash(index),
      parents: index < 51 ? [hash(index + 1)] : [],
      subject: `Commit ${index}`,
      author: 'Fixture',
      committed_at: 1800000000 - index,
      refs: [],
    });
    await serve();
    await page.addInitScript(() => {
      const preview = new URLSearchParams(location.search).has('board');
      history.replaceState(null, '', preview ? '/board/projects/project' : '/projects/project');
    });
    await page.routeWebSocket('**/*', (current) => {
      socket = current;
      current.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (result) => current.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'model/list':
            return reply({ choices: [], current: '' });
          case 'watch/open':
            assert.equal(call.params.kind, 'catalog');
            return reply({ watch_id: '1', seq: '0', bots: [], projects: [project], sessions: [] });
          case 'watch/close':
            return reply(null);
          default:
            assert.fail(`unexpected RPC ${call.method}`);
        }
      });
    });
    await page.route('https://flat.test/api/workspace/**', (route) => {
      const url = new URL(route.request().url());
      assert.equal(url.searchParams.get('directory'), project.directory);
      requests.push(url.pathname);
      switch (url.pathname) {
        case '/api/workspace/tree':
          return route.fulfill({
            json: {
              path: project.directory,
              truncated: false,
              entries: [{ name: 'notes.txt', path: '/fixture/notes.txt', directory: false, symlink: false }],
            },
          });
        case '/api/workspace/file':
          assert.equal(url.searchParams.get('path'), '/fixture/notes.txt');
          return route.fulfill({ contentType: 'text/plain', body: 'isolated file preview' });
        case '/api/workspace/git':
          return route.fulfill({ json: { root: project.directory, files: [] } });
        case '/api/workspace/git/log': {
          assert.equal(url.searchParams.get('limit'), '50');
          const pageCursor = url.searchParams.get('cursor');
          historyRequests.push(pageCursor);
          if (pageCursor === null)
            return route.fulfill({
              json: {
                root: project.directory,
                commits: Array.from({ length: 50 }, (_, index) => commit(index)),
                next_cursor: cursor,
              },
            });
          assert.equal(pageCursor, cursor);
          if (historyRequests.length === 2)
            return route.fulfill({ status: 503, json: { error: 'Fixture page error' } });
          return route.fulfill({
            json: { root: project.directory, commits: [commit(50), commit(51)], next_cursor: null },
          });
        }
        default:
          assert.fail(`unexpected resource request ${url.pathname}`);
      }
    });
    const info = page.getByRole('tab', { name: '信息', exact: true });
    const files = page.getByRole('tab', { name: '文件', exact: true });
    const git = page.getByRole('tab', { name: 'Git', exact: true });
    const debug = page.getByRole('tab', { name: '调试', exact: true });
    await page.goto('https://flat.test/');
    await info.waitFor();
    assert.deepEqual(requests, []);
    await files.click();
    await page.getByRole('treeitem', { name: 'notes.txt' }).click();
    await page.getByText('isolated file preview', { exact: true }).waitFor();
    assert.equal(await debug.count(), 0);
    await Promise.all([
      page.waitForResponse((response) => new URL(response.url()).pathname === '/api/workspace/git'),
      git.click(),
    ]);
    assert.ok(requests.includes('/api/workspace/git'));
    await page.getByRole('tab', { name: '历史', exact: true }).click();
    await page.getByRole('option', { name: /^Commit 0，/ }).waitFor();
    assert.deepEqual(historyRequests, [null]);
    const historyList = page.getByRole('listbox', { name: '提交历史' });
    await historyList.evaluate((list) => (list.scrollTop = list.scrollHeight));
    const retry = page.getByRole('button', { name: '重试读取历史' });
    await retry.waitFor();
    const prior = historyList.getByRole('option', { name: /^Commit 49，/ });
    const previous = await prior.elementHandle();
    await retry.click();
    await historyList.getByRole('option', { name: /^Commit 50，/ }).waitFor();
    assert.ok(await prior.evaluate((node, original) => node === original, previous));
    assert.deepEqual(historyRequests, [null, cursor, cursor]);
    await page.goto('https://flat.test/?board');
    await page.getByRole('tab', { name: '会话', exact: true }).waitFor();
    await files.waitFor();
    await git.waitFor();
    assert.equal(await debug.count(), 0);
    await files.click();
    await page.getByRole('treeitem', { name: 'notes.txt' }).click();
    const preview = page.getByText('isolated file preview', { exact: true });
    await preview.waitFor();
    // The highlighter may replace text spans while the file viewer stays mounted.
    const viewer = page.locator('.source-view .code-content > *');
    const original = await viewer.elementHandle();
    const reads = requests.length;
    project.name = 'Reconnected project';
    await socket.close();
    await page.getByText(project.name, { exact: true }).first().waitFor();
    await preview.waitFor();
    assert.ok(await viewer.evaluate((node, before) => node === before, original));
    assert.equal(requests.length, reads);
  } finally {
    await browser.close();
  }
});
