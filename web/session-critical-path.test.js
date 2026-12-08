import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  clickNewSession,
  makeTurnSession,
  mockTurnRpc,
  readRecoveryValue,
  turnFixture,
  waitForApp,
  waitForRecoveryValue,
} from './test-helpers.js';
import { notifyChange, fixtureMetadata } from './test-fixtures/rpc.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const project = { id: 'p', directory: '/fixture', name: 'Fixture', archived: false };
const previous = makeTurnSession('old', project.id, { title: 'Existing conversation' });
const firstAck = Promise.withResolvers();
const firstStarted = Promise.withResolvers();
const snapshotGate = Promise.withResolvers();
const snapshotStarted = Promise.withResolvers();
const coldStarted = Promise.withResolvers();
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  page.setDefaultTimeout(6000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const gate = Promise.withResolvers();
    window.releaseRecovery = gate.resolve;
    const open = indexedDB.open.bind(indexedDB);
    indexedDB.open = (...args) => {
      const request = open(...args);
      const addEventListener = request.addEventListener.bind(request);
      request.addEventListener = (name, listener, options) => {
        if (name !== 'success') {
          addEventListener(name, listener, options);
          return;
        }
        addEventListener(name, (event) => void gate.promise.then(() => listener(event)), options);
      };
      return request;
    };
  });
  await page.route('**/api/**', (route) => route.fulfill({ json: {} }));
  let fresh;
  const traffic = await mockTurnRpc(page, async ({ method, params }, _socket, rpcState) => {
    switch (method) {
      case 'model/list':
        return { current: 'fixture/coding', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const { scope } = params;
        if (scope.kind === 'session') {
          if (scope.session_id === previous.id) coldStarted.resolve();
          else {
            snapshotStarted.resolve();
            await snapshotGate.promise;
          }
        }
        rpcState.seed(
          turnFixture(
            scope,
            [project],
            fresh ? [previous, fresh] : [previous],
            scope.session_id === previous.id ? 'Known history' : undefined,
          ),
        );
        return null;
      }
      case 'session/start':
        firstStarted.resolve(params);
        await firstAck.promise;
        fresh = makeTurnSession(params.session_id, project.id);
        return {
          session_id: fresh.id,
          branch_id: fresh.selected_branch_id,
          input_item_id: params.input_item_id,
        };
      default:
        throw new Error(`Unexpected RPC ${method}`);
    }
  });
  await page.goto(base, { waitUntil: 'domcontentloaded', timeout: 30000 });
  await waitForApp(page);
  const row = page.locator(`[data-sidebar-projects] .session-row[data-session="${previous.id}"]`);
  await row.click();
  await coldStarted.promise;
  assert.equal(new URL(page.url()).pathname, '/', 'History starts before the local recovery gate opens');
  await page.evaluate(() => window.releaseRecovery());
  await page.getByText('Known history', { exact: true }).waitFor();
  assert.equal(traffic.calls.filter(({ params }) => params?.scope?.session_id === previous.id).length, 1);

  await clickNewSession(page);
  const input = page.locator('#message-input');
  const welcome = page.getByRole('heading', { name: '想做点什么？', exact: true });
  await welcome.waitFor();
  for (const label of ['排查问题', '改进代码']) {
    await page.getByRole('button', { name: label, exact: true }).waitFor();
  }
  await page.getByRole('button', { name: '了解项目', exact: true }).click();
  const firstMessage = '帮我了解这个项目的结构和主要功能';
  assert.equal(await input.inputValue(), firstMessage);
  assert.ok(await input.evaluate((node) => document.activeElement === node));
  assert.equal(traffic.calls.filter(({ method }) => method === 'session/start').length, 0);
  await input.press('Enter');
  const request = await firstStarted.promise;
  assert.deepEqual(await readRecoveryValue(page, `ash.create.${project.id}`), request);
  assert.equal((await readRecoveryValue(page, `ash.input.${project.id}/`)).text, firstMessage);
  assert.equal(await input.inputValue(), firstMessage);
  const inputNode = await input.elementHandle();
  await row.click({ button: 'right' });
  for (const name of ['重命名', '复制会话', '删除会话']) {
    const action = page.getByRole('menuitem', { name, exact: true });
    await action.waitFor();
    assert.equal(await action.isEnabled(), true, `${name} must not be locked by the unrelated first send`);
  }
  await page.keyboard.press('Escape');
  firstAck.resolve();
  await snapshotStarted.promise;
  await page.waitForURL((url) => url.pathname === `/sessions/${request.session_id}`);
  assert.equal(await readRecoveryValue(page, `ash.create.${project.id}`), null);
  assert.equal(await input.inputValue(), '');
  assert.ok(
    await inputNode.evaluate((node) => node.isConnected && node === document.querySelector('#message-input')),
  );
  assert.equal(traffic.calls.filter(({ method }) => method === 'session/start').length, 1);
  assert.equal(
    traffic.calls.filter(({ method }) => method === 'session/create' || method === 'session/send').length,
    0,
  );
  await page.getByText('正在加载会话…', { exact: true }).waitFor();
  assert.equal(await welcome.count(), 0, 'History loading is not an empty conversation');
  snapshotGate.resolve();
  await page.waitForFunction(() => document.querySelector('.conversation-pane')?.dataset.ready === 'true');
  assert.deepEqual(errors, []);
  console.log(
    'PASS cold history starts during recovery; first send and unrelated rows do not wait for history',
  );
  await checkIndependentSessionActions();
  await checkLateProjectList();
} finally {
  firstAck.resolve();
  snapshotGate.resolve();
  await browser.close();
}

async function checkIndependentSessionActions() {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  page.setDefaultTimeout(6000);
  let session = makeTurnSession('actions', project.id, { title: 'Action source' });
  let copy;
  const scopes = new Map();
  const modelSaved = Promise.withResolvers();
  const sendStarted = Promise.withResolvers();
  const sendAck = Promise.withResolvers();
  const stopped = Promise.withResolvers();
  let modelLists = 0;
  const broadcast = (socket) => {
    for (const [id, scope] of scopes) {
      if (scope.kind === 'projects') continue;
      {
        fixtureMetadata(socket).sessions.set(session.id, session);
        notifyChange(socket, id, { kind: 'session_changed', session_id: session.id });
      }
    }
  };
  await page.route('**/api/**', (route) => route.fulfill({ json: {} }));
  await page.addInitScript(() => {
    const gate = Promise.withResolvers();
    window.releaseCopy = gate.resolve;
    const get = Object.getOwnPropertyDescriptor(IDBObjectStore.prototype, 'get').value;
    IDBObjectStore.prototype.get = function (key) {
      const request = get.call(this, key);
      if (this.name !== 'recovery' || key !== window.copyDraftKey) return request;
      window.copyReadPending = true;
      const addEventListener = request.addEventListener.bind(request);
      request.addEventListener = (name, listener, options) => {
        if (name === 'success') {
          addEventListener(name, (event) => void gate.promise.then(() => listener(event)), options);
        } else {
          addEventListener(name, listener, options);
        }
      };
      return request;
    };
  });
  const traffic = await mockTurnRpc(page, async ({ method, params }, socket, rpcState) => {
    switch (method) {
      case 'model/list':
        modelLists++;
        return {
          current: 'fixture/coding',
          choices: [
            { id: 'fixture/coding', name: 'Coding', provider: 'fixture', current: true },
            { id: 'fixture/second', name: 'Second', provider: 'fixture', current: false },
          ],
        };
      case 'subscription/unsubscribe':
        scopes.delete(JSON.stringify(params.scope));
        return null;
      case 'subscription/subscribe': {
        const id = JSON.stringify(params.scope);
        scopes.set(id, params.scope);
        rpcState.seed(turnFixture(params.scope, [project], [session, ...(copy ? [copy] : [])]));
        return null;
      }
      case 'session/setModel':
        session = { ...session, model: params.model, revision: '2' };
        broadcast(socket);
        modelSaved.resolve();
        return null;
      case 'session/send':
        sendStarted.resolve(params);
        session = { ...session, active_turn_id: 'exact-running-turn', revision: '3' };
        broadcast(socket);
        await sendAck.promise;
        return null;
      case 'session/cancel':
        stopped.resolve(params);
        session = { ...session, active_turn_id: null, revision: '4' };
        broadcast(socket);
        return null;
      case 'session/copy':
        copy = makeTurnSession(params.session_id, project.id, { title: 'Action destination' });
        await page.evaluate((key) => (window.copyDraftKey = key), `ash.input.${project.id}/${copy.id}`);
        return null;
      default:
        throw new Error(`Unexpected RPC ${method}`);
    }
  });
  try {
    await page.goto(base, { waitUntil: 'domcontentloaded', timeout: 30000 });
    await waitForApp(page);
    const source = page.locator(`[data-sidebar-projects] .session-row[data-session="${session.id}"]`);
    await source.click();
    await page.waitForFunction(() => document.querySelector('.conversation-pane')?.dataset.ready === 'true');
    await page.getByRole('button', { name: '切换模型' }).click();
    const second = page.getByRole('option', { name: 'Second' });
    await second.waitFor();
    const catalogs = modelLists;
    await second.click();
    await modelSaved.promise;
    const input = page.locator('#message-input');
    await input.fill('Send to the selected branch');
    await page.waitForFunction(() => document.querySelector('#send')?.disabled === false);
    await input.press('Enter');
    assert.equal((await sendStarted.promise).branch_id, session.selected_branch_id);
    assert.equal(modelLists, catalogs, 'changing the session model must not reload the global catalog');
    await page.locator('.composer-stop').click();
    assert.deepEqual(await stopped.promise, { session_id: session.id, turn_id: 'exact-running-turn' });
    sendAck.resolve();
    await page.waitForFunction(
      () => document.querySelector('#composer')?.getAttribute('aria-busy') === 'false',
    );
    await source.click({ button: 'right' });
    await page.getByRole('menuitem', { name: '复制会话' }).click();
    await page.waitForFunction(() => window.copyReadPending === true);
    await source.click({ button: 'right' });
    assert.equal(await page.getByRole('menuitem', { name: '重命名' }).isEnabled(), true);
    assert.equal(traffic.calls.filter(({ method }) => method === 'session/copy').length, 1);
    await page.keyboard.press('Escape');
    await page.evaluate(() => window.releaseCopy());
    await page.waitForURL((url) => url.pathname === `/sessions/${copy.id}`);
    console.log(
      'PASS model switch does not reload global choices; exact stop and source unlock are independent',
    );
  } finally {
    sendAck.resolve();
    await page.close();
  }
}

async function checkLateProjectList() {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  page.setDefaultTimeout(6000);
  const fresh = makeTurnSession('late-project-live', project.id, { title: 'Live conversation' });
  const marker = makeTurnSession('late-project-marker', project.id, { title: 'Old list applied' });
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  try {
    await page.route('**/api/**', (route) => route.fulfill({ json: {} }));
    const traffic = await mockTurnRpc(
      page,
      async ({ method, params }, _socket, rpcState) => {
        if (method === 'model/list') return { current: 'fixture/coding', choices: [] };
        if (method === 'subscription/unsubscribe') return null;
        if (method === 'subscription/subscribe') {
          rpcState.seed(turnFixture(params.scope, [project], [fresh], 'Live body'));
          return null;
        }
        throw new Error(`Unexpected RPC ${method}`);
      },
      {
        readMetadata: async (call, metadata) => {
          if (call.method === 'project/sessions') {
            started.resolve();
            await release.promise;
            return [marker];
          }
          return metadata.read(call.method, call.params);
        },
      },
    );
    await page.goto(`${base}/sessions/${fresh.id}`, { waitUntil: 'domcontentloaded', timeout: 30000 });
    await started.promise;
    const historyCall = traffic.calls.findIndex(({ method }) => method === 'session/history');
    const directoryCall = traffic.calls.findIndex(({ method }) => method === 'project/sessions');
    assert.ok(historyCall >= 0 && historyCall < directoryCall);
    await waitForApp(page);
    await page.getByText('Live body', { exact: true }).waitFor();
    const row = page.locator(`[data-sidebar-projects] .session-row[data-session="${fresh.id}"]`);
    await row.waitFor();
    const input = page.locator('#message-input');
    const draft = 'Draft survives an older project list';
    await input.fill(draft);
    const key = `ash.input.${project.id}/${fresh.id}`;
    const saved = await waitForRecoveryValue(page, key, (value) => value?.text === draft);
    const inputNode = await input.elementHandle();
    await input.focus();
    release.resolve();
    await page.locator(`[data-sidebar-projects] .session-row[data-session="${marker.id}"]`).waitFor();
    assert.equal(await row.isVisible(), true);
    assert.equal(await input.inputValue(), draft);
    assert.deepEqual(await readRecoveryValue(page, key), saved);
    assert.ok(await inputNode.evaluate((node) => node.isConnected && node === document.activeElement));
    assert.equal(new URL(page.url()).pathname, `/sessions/${fresh.id}`);
    assert.deepEqual(errors, []);
    console.log('PASS late project list preserves the live session and durable draft');
  } finally {
    release.resolve();
    await page.close();
  }
}
