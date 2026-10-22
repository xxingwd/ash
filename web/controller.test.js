import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeSession, mockRpc, waitForApp, clickNewSession } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage();
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const project = { id: 'controller-project', directory: '/fixture/controller', name: 'Controller', archived: false };
const sessions = [
  makeSession('session-a', project.id, { model: 'fixture/a', title: 'Session A' }),
  makeSession('session-b', project.id, { model: 'fixture/b', title: 'Session B' }),
];
const subscriptions = new Map();
let registration = 0, delayModels = false, finishModels, finishBranch;
const modelStarted = Promise.withResolvers();
const branchStarted = Promise.withResolvers();
function emit(event) {
  for (const [subscription_id, { socket, scope }] of subscriptions)
    if (scope.kind === 'projects' || scope.kind === 'session')
      socket.send(JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id, event } }));
}
await page.addInitScript(({ project, sessions }) => {
  localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: sessions[0].id }));
  for (const session of sessions)
    localStorage.setItem(`ash.branch.${session.id}`, JSON.stringify({
      action: 'select', target: session.selected_branch_id,
      params: { session_id: session.id, branch_id: session.selected_branch_id, expected_revision: '1' },
    }));
}, { project, sessions });
await mockRpc(page, async (call, socket) => {
  switch (call.method) {
    case 'initialize': return { protocol_version: 1 };
    case 'subscription/subscribe': {
      const scope = call.params.scope, subscription_id = String(++registration);
      subscriptions.set(subscription_id, { socket, scope });
      return { subscription_id, snapshot: {
        scope, projects: scope.kind === 'projects' ? [project] : [],
        sessions: scope.kind === 'projects' ? [] : sessions,
        messages: [], branches: [],
      } };
    }
    case 'subscription/unsubscribe':
      subscriptions.delete(call.params.subscription_id);
      return null;
    case 'model/list': {
      const current = call.params.current || 'fixture/default';
      if (delayModels) {
        delayModels = false;
        await new Promise(resolve => { finishModels = resolve; modelStarted.resolve(); });
      }
      return { current, choices: ['fixture/a', 'fixture/b', 'fixture/default'].map(id => ({
        id, name: `${current}:${id}`, provider: 'fixture', current: id === current, recent: true,
      })) };
    }
    case 'branch/select':
      await new Promise(resolve => { finishBranch = resolve; branchStarted.resolve(); });
      return { snapshot: { scope: { kind: 'session', session_id: 'session-a' }, projects: [], sessions, messages: [], branches: [] }, draft: null };
    default: throw new Error(`Unexpected controller RPC: ${call.method}`);
  }
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('.model-trigger').filter({ hasText: 'fixture/default:fixture/a' }).waitFor();
  await page.getByRole('button', { name: '确认上次分支结果', exact: true }).click();
  await branchStarted.promise;
  delayModels = true;
  emit({ kind: 'preferences', model: 'fixture/default' });
  await modelStarted.promise;
  await page.locator('.session-row[data-session="session-b"]').click();
  const model = page.locator('.model-trigger');
  await model.filter({ hasText: 'fixture/default:fixture/b' }).waitFor();
  finishModels();
  await page.waitForTimeout(100);
  assert.ok((await model.textContent()).includes('fixture/default:fixture/b'), 'A global model catalog update preserves the current session model selection');
  emit({ kind: 'session', view: { ...sessions[1], model: 'fixture/a', revision: '2' } });
  await model.filter({ hasText: 'fixture/default:fixture/a' }).waitFor();
  emit({ kind: 'session', view: { ...sessions[1], revision: '3' } });
  await model.filter({ hasText: 'fixture/default:fixture/b' }).waitFor();
  finishBranch();
  await page.waitForFunction(() => localStorage.getItem('ash.branch.session-a') === null);
  assert.equal(await page.getByRole('button', { name: '确认上次分支结果', exact: true }).count(), 1,
    'Completing a branch operation in another session preserves this session’s pending confirmation');

  await page.locator('#composer input[type="file"]').setInputFiles({
    name: 'pixel.png', mimeType: 'image/png',
    buffer: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aL1sAAAAASUVORK5CYII=', 'base64'),
  });
  await page.locator('.composer-image').waitFor();
  emit({ kind: 'session_deleted', session_id: 'session-b' });
  await page.locator('#composer').waitFor({ state: 'hidden' });
  await clickNewSession(page);
  await page.locator('#composer').waitFor({ state: 'visible' });
  assert.equal(await page.locator('.composer-image').count(), 0, 'Deleting a session cannot transfer its attachments into a new draft');
  assert.deepEqual(errors, []);
  console.log('Controller: stale model responses, branch confirmation ownership and deleted-session attachment isolation pass');
} catch (error) {
  console.error(await page.locator('body').innerText());
  throw error;
} finally {
  await browser.close();
}
