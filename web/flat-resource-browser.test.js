import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';
import { mockTextConversation } from './test-fixtures/conversation.js';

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

await test('Chinese file links jump to wrapped source lines without pinning the reader', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const path = 'docs/01-接口文档/IoT设备周月统计接口文档.md';
    const body = Array.from({ length: 360 }, (_, i) =>
      i % 5 === 0 ? '表格内容自动换行'.repeat(10) : '第 ' + (i + 1) + ' 行',
    ).join('\n');
    const requests = [];
    await serve();
    await mockTextConversation(
      page,
      [path + ':110', '`' + path + ':42:7`', '[查看原文](' + path + ')'].join('\n\n'),
    );
    await page.route('**/api/workspace/path?*', (route) => {
      assert.equal(new URL(route.request().url()).searchParams.get('path'), path);
      requests.push('path');
      return route.fulfill({ json: { path: '/fixture/render/' + path, directory: false } });
    });
    await page.route('**/api/workspace/file?*', (route) => {
      requests.push('file');
      return route.fulfill({ contentType: 'text/plain;charset=utf-8', body });
    });
    await page.goto('https://flat.test/sessions/render-session');
    const links = page.locator('.markdown a[data-resource-path]');
    const source = page.locator('.source-view');
    const jump = async (index, line) => {
      await links.nth(index).click();
      await page.waitForFunction((number) => {
        const viewport = document.querySelector('.source-view');
        const row = viewport
          ?.querySelector('.code-content')
          ?.firstElementChild?.shadowRoot?.querySelector('[data-line="' + number + '"]');
        if (!row) return false;
        const top = row.getBoundingClientRect().top - viewport.getBoundingClientRect().top;
        return top > 0 && top < 80;
      }, line);
    };
    await jump(0, 110);
    const original = await source.elementHandle();
    const top = await source.evaluate((node) => node.scrollTop);
    await source.hover();
    await page.mouse.wheel(0, 1200);
    await page.waitForFunction((top) => document.querySelector('.source-view').scrollTop > top + 500, top);
    await page.setViewportSize({ ...page.viewportSize(), height: 900 });
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    assert.ok((await source.evaluate((node) => node.scrollTop)) > top + 500);
    await jump(0, 110);
    await jump(1, 42);
    assert.ok(await source.evaluate((node, before) => node === before, original));
    await links.nth(2).click();
    await page.locator('.markdown-preview').waitFor();
    await jump(0, 110);
    assert.deepEqual(requests, ['path', 'file']);
  } finally {
    await browser.close();
  }
});
