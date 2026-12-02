import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeTurnSession, turnFixture, mockTurnRpc, waitForApp, clickNewSession } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = {
  id: 'navigation-project',
  directory: '/fixture/navigation',
  name: 'Navigation',
  archived: false,
};
const sessions = ['a', 'b', 'c'].map((id) =>
  makeTurnSession(id, project.id, { title: `Session ${id.toUpperCase()}` }),
);
const held = new Map(),
  observations = new Map(),
  calls = [],
  reads = [];
const creationStarted = Promise.withResolvers(),
  creationReceipt = Promise.withResolvers(),
  creationObserved = Promise.withResolvers(),
  creationHistory = Promise.withResolvers();
let hold = true,
  finishModels;
let projectReadGate;
await page.addInitScript(() => localStorage.setItem('ash.last-session', JSON.stringify({ id: 'a' })));
await mockTurnRpc(
  page,
  async (call, socket, rpcState) => {
    calls.push(call);
    switch (call.method) {
      case 'model/list':
        await new Promise((resolve) => {
          finishModels = resolve;
        });
        return {
          current: 'fixture/coding',
          choices: [
            { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true },
          ],
        };
      case 'subscription/unsubscribe':
        observations.delete(JSON.stringify(call.params.scope));
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope,
          id = JSON.stringify(scope);
        observations.set(id, { scope, socket });
        rpcState.seed(turnFixture(scope, [project], sessions));
        return null;
      }
      case 'session/history': {
        const { session_id } = call.params;
        const selected = sessions.find((session) => session.id === session_id);
        if (!selected) throw Object.assign(new Error('not found'), { kind: 'NotFound' });
        if (hold) {
          if (!held.has(session_id)) held.set(session_id, Promise.withResolvers());
          await held.get(session_id).promise;
        }
        if (selected.title === 'Created draft') {
          creationObserved.resolve();
          await creationHistory.promise;
        }
        const text = `${selected.title} content\n\nFile: \`note.md\`\n\nLine: \`note.md:120\`\n\nLine: \`note.md:180\``;
        return turnFixture({ kind: 'session', session_id }, [project], sessions, text).history;
      }
      case 'session/start':
        sessions.push(makeTurnSession(call.params.session_id, project.id, { title: 'Created draft' }));
        creationStarted.resolve();
        await creationReceipt.promise;
        return {
          session_id: call.params.session_id,
          branch_id: `${call.params.session_id}-branch`,
          input_item_id: call.params.input_item_id,
        };
      default:
        throw new Error(`Unexpected navigation RPC ${call.method}`);
    }
  },
  {
    history: true,
    async readMetadata(call, metadata) {
      if (call.method === 'project/sessions' && projectReadGate) {
        projectReadGate.started.resolve();
        await projectReadGate.read.promise;
      }
      return metadata.read(call.method, call.params);
    },
  },
);
await page.route('**/api/workspace/**', async (route) => {
  const url = new URL(route.request().url());
  reads.push(url.pathname);
  if (url.pathname.endsWith('/file')) {
    await route.fulfill({
      contentType: 'text/markdown',
      body:
        '# Session-owned file\n\n' +
        Array.from({ length: 200 }, (_, i) => `Retained line ${i + 1}`).join('\n'),
    });
    return;
  }
  const result = url.pathname.endsWith('/tree')
    ? {
        path: project.directory,
        entries: [
          { name: 'note.md', path: `${project.directory}/note.md`, directory: false, symlink: false },
        ],
        truncated: false,
      }
    : { path: `${project.directory}/note.md`, directory: false };
  await route.fulfill({ json: result });
});
const choose = (id) => page.locator(`[data-sidebar-projects] .session-row[data-session="${id}"]`).click();
const selected = (id) =>
  page.locator(`[data-sidebar-projects] .session-row[data-session="${id}"].selected`).waitFor();
const waitForHistory = async (id) => {
  for (let frame = 0; frame < 150 && !held.has(id); frame++)
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
  assert.ok(held.has(id), `History for ${id} started without waiting for previous reads`);
};
const content = (id) =>
  page.locator('#conversation').getByText(`Session ${id.toUpperCase()} content`, { exact: false }).waitFor();
try {
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207'}/sessions/a`);
  // The deep link remains loading until its intentionally held history read is released.
  await page.locator('[data-sidebar-projects] .session-row[data-session="a"]').waitFor();
  assert.equal(
    new URL(page.url()).pathname,
    '/sessions/a',
    'The restored session has a canonical browser path',
  );
  await page.waitForFunction(() => document.querySelector('.session-row[data-session="a"]'));
  await waitForHistory('a');
  await choose('b');
  await selected('b');
  await waitForHistory('b');
  assert.equal(new URL(page.url()).pathname, '/sessions/b');
  assert.equal(await page.locator('#message-input').getAttribute('placeholder'), '向 Ash 发送消息…');
  assert.equal(
    await page.locator('#message-input').isEnabled(),
    true,
    'Connecting does not restyle the composer',
  );
  await choose('c');
  await selected('c');
  await waitForHistory('c');
  held.get('c').resolve();
  await content('c');
  held.get('b').reject(new Error('stale session B failure'));
  held.get('a').resolve();
  await page.waitForTimeout(80);
  await selected('c');
  assert.equal(await page.getByText('stale session B failure', { exact: true }).count(), 0);
  assert.equal(
    calls.filter((call) => call.method === 'model/list').length,
    1,
    'Navigation does not request a model catalog',
  );
  assert.equal(reads.length, 0, 'Unopened file and Git panels do no IO');
  assert.equal(
    [...observations.values()].filter(({ scope }) => scope.kind === 'session').length,
    1,
    'Released pending scopes are unsubscribed',
  );
  finishModels();
  hold = false;

  await page.locator('#message-input').fill('Draft C');
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  await page.getByRole('treeitem', { name: 'note.md', exact: true }).dblclick();
  await page.locator('.markdown-preview:visible').getByText('Session-owned file').waitFor();
  await page.getByRole('button', { name: '切换 Markdown 预览', exact: true }).click();
  await page.locator('.source-view:visible [data-content]').first().waitFor();
  await page.locator('.source-view:visible').evaluate((node) => (node.scrollTop = 220));
  const position = await page.locator('.source-view:visible').evaluate((node) => node.scrollTop);
  assert.ok(position > 0);
  const toggle = page.getByRole('button', { name: '显示文件树', exact: true });
  await toggle.click();
  await choose('a');
  await content('a');
  assert.equal(await page.locator('#message-input').inputValue(), '');
  assert.equal(
    await page.getByRole('tab', { name: '信息', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.locator('#message-input').fill('Draft A');
  hold = true;
  held.clear();
  await choose('c');
  await selected('c');
  // Cached transcript remains visible while its history refresh is pending.
  await content('c');
  assert.equal(await page.locator('#message-input').inputValue(), 'Draft C');
  assert.equal(
    await page.locator('.model-trigger').isEnabled(),
    true,
    'A pending history refresh does not disable model selection',
  );
  assert.equal(
    await page.getByRole('tab', { name: '文件', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.locator('.source-view:visible').waitFor();
  await page.waitForFunction(
    (top) =>
      Math.abs(document.querySelector('.workspace-tab-content:not([hidden]) .source-view')?.scrollTop - top) <
      2,
    position,
  );
  assert.equal(
    await toggle.getAttribute('aria-pressed'),
    'false',
    'Each session retains its own browser visibility and selection',
  );
  await waitForHistory('c');
  held.get('c').resolve();
  await page.locator('#message-input:not([disabled])').waitFor();
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  await page.getByRole('link', { name: 'note.md', exact: true }).click();
  await page.getByRole('tab', { name: 'note.md', exact: true }).waitFor();
  await page.getByRole('link', { name: 'note.md:120', exact: true }).click();
  await page.getByRole('button', { name: '切换 Markdown 预览', exact: true }).click();
  await page.locator('.source-view:visible [data-content]').first().waitFor();
  await page.waitForFunction(
    () => document.querySelector('.workspace-tab-content:not([hidden]) .source-view')?.scrollTop > 1000,
  );
  await page.locator('.source-view:visible').getByText('Retained line 120', { exact: true }).waitFor();
  const firstLinePosition = await page.locator('.source-view:visible').evaluate((node) => node.scrollTop);
  const sourceNode = await page.locator('.source-view:visible').elementHandle();
  const fileReads = reads.filter((path) => path.endsWith('/file')).length;
  await page.getByRole('link', { name: 'note.md:180', exact: true }).click();
  await page.waitForFunction(
    (top) =>
      document.querySelector('.workspace-tab-content:not([hidden]) .source-view')?.scrollTop > top + 400,
    firstLinePosition,
  );
  await page.locator('.source-view:visible').getByText('Retained line 180', { exact: true }).waitFor();
  assert.ok(
    await sourceNode.evaluate(
      (node) =>
        node.isConnected &&
        node === document.querySelector('.workspace-tab-content:not([hidden]) .source-view'),
    ),
    'A different line keeps the same mounted source viewport',
  );
  assert.equal(
    reads.filter((path) => path.endsWith('/file')).length,
    fileReads,
    'A line jump does not reread the file',
  );
  assert.equal(
    await page.getByRole('tab', { name: 'note.md', exact: true }).count(),
    1,
    'Another line reuses the same panel and updates its target',
  );
  hold = false;
  await choose('a');
  await content('a');
  assert.equal(
    await page.getByRole('tab', { name: 'note.md', exact: true }).count(),
    0,
    'Custom tabs belong to their opening session',
  );
  assert.equal(await page.locator('#message-input').inputValue(), 'Draft A');
  await clickNewSession(page);
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  await page.getByRole('treeitem', { name: 'note.md', exact: true }).dblclick();
  await page.locator('.markdown-preview:visible').getByText('Session-owned file').waitFor();
  const composer = await page.locator('#message-input').elementHandle();
  const documentToken = await page.evaluate(() => (window.navigationDocument = crypto.randomUUID()));
  await page.locator('#message-input').fill('Create once');
  await page.locator('#message-input').press('Enter');
  await creationStarted.promise;
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(
    new URL(page.url()).pathname,
    `/projects/${project.id}`,
    'Creation waits for its receipt before publishing a detail URL',
  );
  assert.equal(await page.getByRole('heading', { name: '会话不存在' }).count(), 0);
  assert.equal(await page.locator('#message-input').inputValue(), 'Create once');
  assert.equal(
    calls.filter((call) => call.method === 'session/send').length,
    0,
    'The first send does not use the existing-session RPC',
  );
  creationReceipt.resolve();
  await creationObserved.promise;
  const created = sessions.find((session) => session.title === 'Created draft');
  await page.waitForURL(`**/sessions/${created.id}`);
  await page.waitForFunction(() => document.querySelector('#message-input')?.value === '');
  assert.equal(
    await composer.evaluate((node) => node === document.querySelector('#message-input')),
    true,
    'The acknowledged start retains its composer while history is pending',
  );
  creationHistory.resolve();
  await page
    .locator('[data-sidebar-projects] .session-row.selected')
    .filter({ hasText: 'Created draft' })
    .waitFor();
  await page.waitForURL(`**/sessions/${created.id}`);
  await page.waitForFunction(() => document.querySelector('#message-input')?.value === '');
  assert.equal(
    await composer.evaluate((node) => node === document.querySelector('#message-input')),
    true,
    'Promotion retains the composer node',
  );
  assert.equal(
    await page.evaluate(() => window.navigationDocument),
    documentToken,
    'Promotion does not reload the document',
  );
  assert.equal(
    await page.getByRole('tab', { name: '文件', exact: true }).getAttribute('aria-selected'),
    'true',
    'Creating a durable session keeps the draft workspace',
  );
  await page.locator('.markdown-preview:visible').getByText('Session-owned file').waitFor();
  assert.equal(calls.filter((call) => call.method === 'session/start').length, 1);
  assert.equal(calls.filter((call) => call.method === 'session/create').length, 0);
  assert.equal(calls.filter((call) => call.method === 'session/send').length, 0);
  assert.equal(calls.find((call) => call.method === 'session/start').params.session_id, created.id);
  await page.goBack();
  await selected('a');
  assert.equal(new URL(page.url()).pathname, '/sessions/a', 'Promotion replaces the draft history entry');
  await page.goForward();
  await selected(created.id);
  await page.reload();
  await waitForApp(page);
  await selected(created.id);
  assert.equal(
    new URL(page.url()).pathname,
    `/sessions/${created.id}`,
    'Refresh restores the explicit detail URL',
  );
  assert.equal(calls.filter((call) => call.method === 'session/start').length, 1);
  assert.equal(
    calls.filter((call) => call.method === 'session/send').length,
    0,
    'History and refresh never repeat the first send',
  );

  projectReadGate = { started: Promise.withResolvers(), read: Promise.withResolvers() };
  const base = new URL(page.url()).origin;
  await page.goto(`${base}/sessions/a`);
  await projectReadGate.started.promise;
  await page.evaluate((path) => {
    history.pushState(null, '', path);
    dispatchEvent(new PopStateEvent('popstate'));
  }, `/projects/${project.id}`);
  projectReadGate.read.resolve();
  await waitForApp(page);
  await page.locator('#message-input').waitFor();
  assert.equal(
    new URL(page.url()).pathname,
    `/projects/${project.id}`,
    'Startup resolves the latest browser location after hydration',
  );
  assert.equal(
    await page.locator('.session-row.selected').count(),
    0,
    'An explicit project URL opens its draft instead of restoring the last session',
  );
  projectReadGate = null;

  await page.goto(`${base}/sessions/missing`);
  await waitForApp(page);
  await page.getByRole('heading', { name: '会话不存在' }).waitFor();
  assert.equal(
    new URL(page.url()).pathname,
    '/sessions/missing',
    'Missing sessions retain their requested URL',
  );
  assert.equal(
    await page.locator('#message-input').isVisible(),
    false,
    'An invalid deep link clears the previous selection',
  );
  assert.deepEqual(errors, []);
  console.log(
    'Navigation: delayed and reversed responses, stale errors, released scopes, retained workspace, receipt-before-history creation, history and refresh pass',
  );
} catch (error) {
  console.error(await page.locator('body').innerText());
  throw error;
} finally {
  await browser.close();
}
