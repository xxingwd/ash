import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeSession,
  makeMessage,
  makeBranch,
  textPart,
  mockRpc,
  waitForApp,
  clickNewSession,
} from './test-helpers.js';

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
  makeSession(id, project.id, { title: `Session ${id.toUpperCase()}` }),
);
const held = new Map(),
  observations = new Map(),
  calls = [],
  reads = [];
const creationObserved = Promise.withResolvers(),
  creationSnapshot = Promise.withResolvers();
let registration = 0,
  hold = true,
  finishModels;
let projectSnapshotGate;
await page.addInitScript(
  ({ project }) => localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: 'a' })),
  { project },
);
await mockRpc(page, async (call, socket) => {
  calls.push(call);
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 12, instance_id: 'fixture-instance' };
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
      observations.delete(call.params.subscription_id);
      return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope,
        id = String(++registration);
      observations.set(id, { scope, socket });
      if (scope.kind === 'project' && projectSnapshotGate) {
        projectSnapshotGate.started.resolve();
        await projectSnapshotGate.snapshot.promise;
      }
      if (scope.kind === 'session' && hold) {
        try {
          await new Promise((resolve, reject) => held.set(scope.session_id, { resolve, reject }));
        } catch (error) {
          observations.delete(id);
          throw error;
        }
      }
      const selected = sessions.find((session) => session.id === scope.session_id);
      if (scope.kind === 'session' && selected?.title === 'Created draft') {
        creationObserved.resolve();
        await creationSnapshot.promise;
      }
      const messages = selected
        ? [
            makeMessage(`${selected.id}-message`, selected.id, [
              textPart(
                `${selected.id}-text`,
                `${selected.title} content\n\nFile: \`note.md\`\n\nLine: \`note.md:120\`\n\nLine: \`note.md:180\``,
              ),
            ]),
          ]
        : [];
      return {
        subscription_id: id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : selected ? [selected] : sessions,
          messages,
          branches: selected ? [makeBranch(selected.id, messages[0].id)] : [],
        },
      };
    }
    case 'session/create':
      sessions.push(makeSession(call.params.session_id, project.id, { title: 'Created draft' }));
      return null;
    case 'session/send':
      return null;
    default:
      throw new Error(`Unexpected navigation RPC ${call.method}`);
  }
});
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
const content = (id) =>
  page.locator('#conversation').getByText(`Session ${id.toUpperCase()} content`, { exact: false }).waitFor();
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207');
  await waitForApp(page);
  await selected('a');
  assert.equal(
    new URL(page.url()).pathname,
    '/sessions/a',
    'The restored session has a canonical browser path',
  );
  await page.waitForFunction(() => document.querySelector('.session-row[data-session="a"]'));
  assert.ok(held.has('a'), 'Initial detail loads in the background');
  await choose('b');
  await selected('b');
  assert.equal(new URL(page.url()).pathname, '/sessions/b');
  assert.equal(await page.locator('#message-input').getAttribute('placeholder'), '向 Ash 发送消息…');
  assert.equal(
    await page.locator('#message-input').isEnabled(),
    true,
    'Connecting does not restyle the composer',
  );
  await choose('c');
  await selected('c');
  assert.ok(held.has('b') && held.has('c'), 'The latest click starts without waiting for previous requests');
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
  await choose('c');
  await selected('c');
  // Cached transcript remains visible while its fresh subscription is pending.
  await content('c');
  assert.equal(await page.locator('#message-input').inputValue(), 'Draft C');
  assert.equal(
    await page.locator('.model-trigger').isEnabled(),
    true,
    'A pending session subscription does not disable model selection',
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
  const firstLinePosition = await page.locator('.source-view:visible').evaluate((node) => node.scrollTop);
  await page.getByRole('link', { name: 'note.md:180', exact: true }).click();
  await page.waitForFunction(
    (top) =>
      document.querySelector('.workspace-tab-content:not([hidden]) .source-view')?.scrollTop > top + 400,
    firstLinePosition,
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
  await creationObserved.promise;
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(
    new URL(page.url()).pathname,
    `/projects/${project.id}`,
    'Creation waits for its snapshot before publishing a detail URL',
  );
  assert.equal(await page.getByText('找不到该会话。', { exact: true }).count(), 0);
  assert.equal(await page.locator('#message-input').inputValue(), 'Create once');
  assert.equal(
    calls.filter((call) => call.method === 'session/send').length,
    0,
    'The first send waits for the branch snapshot',
  );
  creationSnapshot.resolve();
  await page
    .locator('[data-sidebar-projects] .session-row.selected')
    .filter({ hasText: 'Created draft' })
    .waitFor();
  const created = sessions.find((session) => session.title === 'Created draft');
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
  assert.equal(calls.filter((call) => call.method === 'session/create').length, 1);
  assert.equal(calls.filter((call) => call.method === 'session/send').length, 1);
  assert.equal(calls.find((call) => call.method === 'session/send').params.branch_id, `${created.id}-branch`);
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
  assert.equal(calls.filter((call) => call.method === 'session/create').length, 1);
  assert.equal(
    calls.filter((call) => call.method === 'session/send').length,
    1,
    'History and refresh never repeat the first send',
  );

  projectSnapshotGate = { started: Promise.withResolvers(), snapshot: Promise.withResolvers() };
  const base = new URL(page.url()).origin;
  await page.goto(`${base}/sessions/a`);
  await projectSnapshotGate.started.promise;
  await page.evaluate((path) => {
    history.pushState(null, '', path);
    dispatchEvent(new PopStateEvent('popstate'));
  }, `/projects/${project.id}`);
  projectSnapshotGate.snapshot.resolve();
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
  projectSnapshotGate = null;

  await page.goto(`${base}/sessions/missing`);
  await waitForApp(page);
  await page.getByText('找不到该会话。', { exact: true }).waitFor();
  assert.equal(new URL(page.url()).pathname, '/');
  assert.equal(
    await page.locator('#message-input').isVisible(),
    false,
    'An invalid deep link clears the previous selection',
  );
  assert.deepEqual(errors, []);
  console.log(
    'Navigation: delayed and reversed responses, stale errors, shared leases, retained workspace, snapshot-before-send creation, history and refresh pass',
  );
} catch (error) {
  console.error(await page.locator('body').innerText());
  throw error;
} finally {
  await browser.close();
}
