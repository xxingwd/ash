import { notifyChange, fixtureMetadata } from './test-fixtures/rpc.js';
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeTurnSession,
  mockTurnRpc,
  turnFixture,
  waitForApp,
  clickNewSession,
  readRecoveryValue,
  seedRecovery,
  waitForRecoveryValue,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage();
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = {
  id: 'controller-project',
  directory: '/fixture/controller',
  name: 'Controller',
  archived: false,
};
const otherProject = {
  id: 'other-controller-project',
  directory: '/fixture/other-controller',
  name: 'Other controller',
  archived: false,
};
const sessions = [
  makeTurnSession('session-a', project.id, { model: 'fixture/a', title: 'Session A' }),
  makeTurnSession('session-b', project.id, { model: 'fixture/b', title: 'Session B' }),
];
const subscriptions = new Map();
let delayModels = false,
  finishModels,
  finishBranch,
  finishCopy,
  copyOutcome;
let copyStarted;
const modelStarted = Promise.withResolvers();
const branchStarted = Promise.withResolvers();
let defaultModel = 'fixture/default';
let modelRequests = 0;
let reorderRequests = 0;
function emit(event) {
  for (const [scopeKey, { socket, scope }] of subscriptions)
    if (scope.kind === 'project' || scope.kind === 'session') notifyChange(socket, scopeKey, event);
}
function emitSession(view) {
  for (const { socket } of subscriptions.values()) fixtureMetadata(socket).sessions.set(view.id, view);
  emit({ kind: 'session_changed', session_id: view.id });
}
await page.addInitScript(
  ({ sessions }) => localStorage.setItem('ash.last-session', JSON.stringify({ id: sessions[0].id })),
  { sessions },
);
await mockTurnRpc(page, async (call, socket, rpcState) => {
  switch (call.method) {
    case 'subscription/subscribe': {
      const scope = call.params.scope,
        scopeKey = JSON.stringify(scope);
      subscriptions.set(scopeKey, { socket, scope });
      rpcState.seed(turnFixture(scope, [project, otherProject], sessions));
      return null;
    }
    case 'subscription/unsubscribe':
      subscriptions.delete(JSON.stringify(call.params.scope));
      return null;
    case 'model/list': {
      modelRequests++;
      const current = call.params.current || defaultModel;
      if (delayModels) {
        delayModels = false;
        await new Promise((resolve) => {
          finishModels = resolve;
          modelStarted.resolve();
        });
      }
      return {
        current,
        choices: ['fixture/a', 'fixture/b', 'fixture/default', 'fixture/remote'].map((id) => ({
          id,
          name: `${current}:${id}`,
          provider: 'fixture',
          current: id === current,
          recent: true,
        })),
      };
    }
    case 'project/reorder':
      reorderRequests++;
      return null;
    case 'branch/select':
      await new Promise((resolve) => {
        finishBranch = resolve;
        branchStarted.resolve();
      });
      return {
        session: sessions[0],
        branches: turnFixture({ kind: 'session', session_id: 'session-a' }, [project], sessions).branches,
        draft: null,
      };
    case 'session/copy':
      await new Promise((resolve) => {
        finishCopy = resolve;
        copyStarted.resolve();
      });
      throw Object.assign(new Error('Copy rejected'), { kind: copyOutcome });
    default:
      throw new Error(`Unexpected controller RPC: ${call.method}`);
  }
});
async function checkLateConfirmationFeedback() {
  for (const [destination, visible] of [
    ['/sessions/session-b', false],
    ['/board/sessions/session-b', false],
    ['/board/sessions/session-a', true],
    ['/sessions/session-a', true],
  ]) {
    const recovery = await browser.newPage();
    const failures = [];
    recovery.on('pageerror', (error) => failures.push(error.message));
    const observed = new Map();
    const started = Promise.withResolvers();
    const reply = Promise.withResolvers();
    let attempts = 0;
    const requests = [];
    let queued = null;
    try {
      await mockTurnRpc(
        recovery,
        async (call, socket, rpcState) => {
          switch (call.method) {
            case 'model/list':
              return { current: 'fixture/a', choices: [] };
            case 'subscription/subscribe': {
              const scope = call.params.scope;
              const scopeKey = JSON.stringify(scope);
              observed.set(scopeKey, { socket, scope });
              rpcState.seed(turnFixture(scope, [project], sessions));
              return null;
            }
            case 'subscription/unsubscribe':
              observed.delete(JSON.stringify(call.params.scope));
              return null;
            case 'session/queue':
              return {
                branch_id: call.params.branch_id,
                after: call.params.after ?? null,
                turns: queued ? [queued.turn] : [],
                items: queued ? [queued.item] : [],
                next: null,
              };
            case 'session/send':
              requests.push(structuredClone(call.params));
              if (++attempts === 1)
                throw Object.assign(new Error('Send outcome unknown'), { kind: 'OutcomeUnknown' });
              started.resolve();
              await reply.promise;
              throw Object.assign(new Error('Confirmation identity conflict'), { kind: 'Conflict' });
            default:
              throw new Error(`Unexpected confirmation RPC: ${call.method}`);
          }
        },
        { queue: true },
      );
      await recovery.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/sessions/session-a`);
      await waitForApp(recovery);
      await recovery.locator('#message-input').fill('Keep uncertain draft A');
      await recovery.locator('#send').click();
      await recovery.getByText('Send outcome unknown', { exact: true }).waitFor();
      await recovery.locator('#dismiss-notice').click();
      await recovery.waitForFunction(async () => {
        const { sessionViews } = await import('/src/session-view.ts');
        return sessionViews.get('session-a')?.inflight.send === null;
      });
      const pending = await readRecoveryValue(recovery, 'ash.uncertain.session-a');
      const accepted = {
        id: pending.id,
        turn_id: 'confirmation-turn',
        position: 0,
        durability: 'confirmed',
        body: {
          kind: 'message',
          source: { kind: 'user' },
          content: [{ kind: 'text', text: 'Keep uncertain draft A', truncated: false }],
          submission: {
            original_branch_id: sessions[0].selected_branch_id,
            original_mode: 'followup',
            queue_order: '1',
            created_at: sessions[0].created_at,
          },
          reply_to: null,
          has_detail: false,
        },
      };
      const turn = {
        id: accepted.turn_id,
        session_id: 'session-a',
        branch_id: sessions[0].selected_branch_id,
        created_at: sessions[0].created_at,
        state: { kind: 'pending', first_item: accepted.id },
        has_output: false,
      };
      queued = { item: accepted, turn };
      for (const [scopeKey, { socket, scope }] of observed)
        if (scope.kind === 'session' && scope.session_id === 'session-a')
          notifyChange(socket, scopeKey, { kind: 'queue_changed', session_id: 'session-a' });
      await started.promise;
      assert.deepEqual(requests[1], requests[0], 'Recovery checks the exact uncertain request identity');
      await recovery.evaluate((path) => {
        history.pushState(history.state, '', path);
        window.dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
      }, destination);
      const input = recovery.locator(
        destination.startsWith('/board/') ? '#message-input-preview' : '#message-input',
      );
      try {
        await input.waitFor({ state: 'visible' });
      } catch (error) {
        console.error(
          'Confirmation navigation state',
          destination,
          await recovery.evaluate(async () => {
            const { ui, previewView } = await import('/src/store.ts');
            const preview = previewView();
            return {
              path: location.pathname,
              surface: ui.surface,
              opened: ui.opened?.key,
              preview: preview?.key,
              active: preview?.workspace.active(),
              input: document.querySelector('#message-input-preview')?.outerHTML,
            };
          }),
        );
        throw error;
      }
      if (!visible) await input.fill('Unrelated draft B');
      await input.evaluate((node) => {
        window.confirmationInput = node;
      });
      reply.resolve();
      await recovery.waitForFunction(async () => {
        const { sessionViews } = await import('/src/session-view.ts');
        const view = sessionViews.get('session-a');
        return view?.uncertain === null && view.inflight.send === null;
      });
      await recovery.evaluate(
        () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
      );
      assert.equal(
        await recovery.locator('#notice').isVisible(),
        visible,
        `Confirmation failure is reported only for the displayed owner: ${destination}`,
      );
      if (visible)
        assert.equal(await recovery.locator('#notice-text').innerText(), 'Confirmation identity conflict');
      assert.equal(await input.inputValue(), visible ? 'Keep uncertain draft A' : 'Unrelated draft B');
      assert.ok(
        await input.evaluate((node) => node === window.confirmationInput && node.isConnected),
        'Late confirmation preserves the visible input node',
      );
      assert.equal(await readRecoveryValue(recovery, 'ash.uncertain.session-a'), null);
      assert.equal(attempts, 2, 'A definitive conflict never automatically resubmits the input');
      if (!visible) {
        await recovery.evaluate(() => {
          history.pushState(history.state, '', '/sessions/session-a');
          window.dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
        });
        await recovery.waitForFunction(
          () => document.querySelector('#message-input')?.value === 'Keep uncertain draft A',
        );
        assert.equal(
          await recovery.locator('#notice').isVisible(),
          false,
          'Returning does not replay stale feedback',
        );
      }
      assert.deepEqual(failures, []);
    } finally {
      await recovery.close();
    }
  }
}

try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('.model-trigger').filter({ hasText: 'fixture/default:fixture/a' }).waitFor();
  const reconnectOrder = await page.evaluate(
    async ({ id, beforeId }) => {
      const { actions } = await import('/src/actions.ts');
      const { subscriptions } = await import('/src/subscriptions.ts');
      const { projectRegistry } = await import('/src/store.ts');
      const before = [...projectRegistry.keys()];
      subscriptions.reset();
      await actions.reorderProject(id, beforeId);
      return {
        before,
        after: [...projectRegistry.keys()],
        ready: subscriptions.isReady({ kind: 'projects' }),
      };
    },
    { id: otherProject.id, beforeId: project.id },
  );
  assert.equal(
    reconnectOrder.ready,
    false,
    'The reconnected projects observation has not installed its snapshot',
  );
  assert.deepEqual(reconnectOrder.before, [project.id, otherProject.id]);
  assert.deepEqual(
    reconnectOrder.after,
    reconnectOrder.before,
    'Sorting before readiness preserves the cached order',
  );
  assert.equal(reorderRequests, 0, 'Sorting before the reconnected projects snapshot sends no RPC');
  await page.getByText('项目列表尚未就绪，请连接后重试排序。', { exact: true }).waitFor();
  await page.locator('#dismiss-notice').click();
  await page.evaluate(async () => {
    const { subscriptions } = await import('/src/subscriptions.ts');
    await subscriptions.restore();
  });
  const initialModelRequests = modelRequests;
  defaultModel = 'fixture/remote';
  emitSession({ ...sessions[0], title: 'Remote default changed' });
  await page.locator('#session-title').getByText('Remote default changed', { exact: true }).waitFor();
  assert.equal(
    modelRequests,
    initialModelRequests,
    'Another client’s default change does not refetch models',
  );
  assert.equal(
    await page.evaluate(async () => (await import('/src/store.ts')).ui.models.current),
    'fixture/default',
    'The cached default stays unchanged until an explicit refresh',
  );
  await page.locator('.model-trigger').click();
  await page.getByRole('option').filter({ hasText: 'fixture/remote:fixture/a' }).waitFor();
  assert.equal(modelRequests, initialModelRequests + 1, 'Opening the model selector refreshes the catalog');
  await page.keyboard.press('Escape');
  await page.getByRole('listbox', { name: '可用模型', exact: true }).waitFor({ state: 'hidden' });
  assert.equal(modelRequests, initialModelRequests + 1, 'Closing the model selector does not refresh it');
  delayModels = true;
  await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    void actions.refreshModels();
  });
  await modelStarted.promise;
  await page.locator('[data-sidebar-projects] .session-row[data-session="session-b"]').click();
  const model = page.locator('.model-trigger');
  await model.filter({ hasText: 'fixture/remote:fixture/b' }).waitFor();
  finishModels();
  await page.waitForTimeout(100);
  assert.ok(
    (await model.textContent()).includes('fixture/remote:fixture/b'),
    'A global model catalog update preserves the current session model selection',
  );
  emitSession({ ...sessions[1], model: 'fixture/a', revision: '2' });
  await model.filter({ hasText: 'fixture/remote:fixture/a' }).waitFor();
  emitSession({ ...sessions[1], revision: '3' });
  await model.filter({ hasText: 'fixture/remote:fixture/b' }).waitFor();

  for (const session of sessions)
    await seedRecovery(page, `ash.branch.${session.id}`, {
      action: 'select',
      target: session.selected_branch_id,
      params: { session_id: session.id, branch_id: session.selected_branch_id, expected_revision: '1' },
    });
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/sessions/session-a`);
  await page.getByRole('button', { name: '确认上次分支结果', exact: true }).click();
  await branchStarted.promise;
  await page.locator('[data-sidebar-projects] .session-row[data-session="session-b"]').click();
  await page.getByRole('button', { name: '确认上次分支结果', exact: true }).waitFor();
  finishBranch();
  await waitForRecoveryValue(page, 'ash.branch.session-a', (value) => value === null);
  assert.equal(
    await page.getByRole('button', { name: '确认上次分支结果', exact: true }).count(),
    1,
    'Completing a branch operation in another session preserves this session’s pending confirmation',
  );

  for (const [source, outcome] of [
    ['session-b', 'Conflict'],
    ['session-a', 'OutcomeUnknown'],
  ]) {
    copyOutcome = outcome;
    copyStarted = Promise.withResolvers();
    await page
      .locator(`[data-sidebar-projects] .session-row[data-session="${source}"]`)
      .click({ button: 'right' });
    await page.locator('[data-menu-action="copy-session"]').click();
    await copyStarted.promise;
    emitSession(sessions[1]);
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    assert.equal(
      await page.getByRole('button', { name: '确认上次复制结果', exact: true }).count(),
      0,
      'Copy recovery UI stays hidden while its request is still running',
    );
    finishCopy();
    await page.getByText('Copy rejected', { exact: true }).waitFor();
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    await page.locator('#dismiss-notice').click();
    if (source !== 'session-b') {
      assert.equal(
        await page.getByRole('button', { name: '确认上次复制结果', exact: true }).count(),
        0,
        'An uncertain copy belongs to its source session',
      );
      await page.locator(`[data-sidebar-projects] .session-row[data-session="${source}"]`).click();
      await page.getByRole('button', { name: '确认上次复制结果', exact: true }).waitFor();
    }
    assert.equal(
      await page.getByRole('button', { name: '确认上次复制结果', exact: true }).count(),
      copyOutcome === 'OutcomeUnknown' ? 1 : 0,
      'Only uncertain copy outcomes need confirmation',
    );
    assert.equal(
      (await readRecoveryValue(page, `ash.copy.${source}`)) !== null,
      copyOutcome === 'OutcomeUnknown',
      'Known copy failures remove their saved request identity',
    );
    if (source !== 'session-b')
      await page.locator('[data-sidebar-projects] .session-row[data-session="session-b"]').click();
  }

  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  const typing = await page.evaluate(() => {
    const original = {
      write: IDBObjectStore.prototype.put,
      frame: window.requestAnimationFrame,
    };
    const measured = { writes: 0, frames: 0 };
    const observer = new MutationObserver(() => {});
    for (const element of document.querySelectorAll('.conversation-header,.model-select,.session-row'))
      observer.observe(element, { subtree: true, childList: true, attributes: true, characterData: true });
    IDBObjectStore.prototype.put = function (value, key) {
      if (this.name === 'recovery' && typeof key === 'string' && key.startsWith('ash.input.'))
        measured.writes++;
      return original.write.call(this, value, key);
    };
    window.requestAnimationFrame = (callback) => {
      measured.frames++;
      return original.frame.call(window, callback);
    };
    const input = document.querySelector('#message-input');
    const started = performance.now();
    try {
      for (let i = 1; i <= 80; i++) {
        input.value = 'x'.repeat(i);
        input.dispatchEvent(new Event('input', { bubbles: true }));
      }
      return {
        ...measured,
        unrelatedChanges: observer.takeRecords().length,
        duration: performance.now() - started,
      };
    } finally {
      observer.disconnect();
      IDBObjectStore.prototype.put = original.write;
      window.requestAnimationFrame = original.frame;
    }
  });
  console.log('Typing work for 80 input events:', typing);
  assert.equal(typing.unrelatedChanges, 0, 'Typing preserves session navigation, heading and model controls');
  assert.equal(typing.writes, 0, 'Draft persistence stays outside the input event');
  assert.equal(typing.frames, 0, 'Typing does not schedule custom textarea resize work');
  await waitForRecoveryValue(
    page,
    'ash.input.controller-project/session-b',
    (value) => value?.text === 'x'.repeat(80),
  );
  await page.locator('#message-input').fill('Save before leaving');
  await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pagehide')));
  assert.equal(
    (
      await waitForRecoveryValue(
        page,
        'ash.input.controller-project/session-b',
        (value) => value?.text === 'Save before leaving',
      )
    ).text,
    'Save before leaving',
    'Leaving the page flushes the latest draft before its debounce expires',
  );

  await page.locator('#message-input').fill('Draft B');
  await page.locator('[data-sidebar-projects] .session-row[data-session="session-a"]').click();
  await page.locator('#message-input').fill('Draft A');
  await page.locator('[data-sidebar-projects] .session-row[data-session="session-b"]').click();
  await page.waitForFunction(() => document.querySelector('#message-input').value === 'Draft B');
  await page.evaluate(async () => {
    document.querySelector('[data-sidebar-projects] .session-row[data-session="session-a"]').click();
    await new Promise(queueMicrotask);
    const input = document.querySelector('#message-input');
    input.value += '!';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await page.waitForFunction(() => document.querySelector('#message-input').value.endsWith('!'));
  assert.equal(
    await page.locator('#message-input').inputValue(),
    'Draft A!',
    'Typing immediately after navigation uses the destination draft',
  );
  await page.locator('[data-sidebar-projects] .session-row[data-session="session-b"]').click();
  await page.waitForFunction(() => document.querySelector('#message-input').value === 'Draft B');

  await page.locator('#composer input[type="file"]').setInputFiles({
    name: 'pixel.png',
    mimeType: 'image/png',
    buffer: Buffer.from(
      'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aL1sAAAAASUVORK5CYII=',
      'base64',
    ),
  });
  await page.locator('.composer-image').waitFor();
  for (const { socket } of subscriptions.values()) fixtureMetadata(socket).sessions.delete('session-b');
  emit({ kind: 'session_deleted', session_id: 'session-b' });
  await page.locator('#composer').waitFor({ state: 'hidden' });
  await page.waitForTimeout(250);
  assert.equal(
    await readRecoveryValue(page, 'ash.input.controller-project/session-b'),
    null,
    'A pending draft save cannot recreate storage for a deleted session',
  );
  await clickNewSession(page);
  await page.locator('#composer').waitFor({ state: 'visible' });
  assert.equal(
    await page.locator('.composer-image').count(),
    0,
    'Deleting a session cannot transfer its attachments into a new draft',
  );
  await seedRecovery(page, 'ash.input.controller-project/session-a', {
    text: 'Restored through preview',
    attachments: [],
  });
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/board/sessions/session-a`);
  await waitForApp(page);
  await page.locator('#message-input-preview').waitFor();
  assert.equal(
    await page.locator('#message-input-preview').inputValue(),
    'Restored through preview',
    'Direct board entry restores the same persisted draft as formal session navigation',
  );
  const unvisited = makeTurnSession('unvisited-session', project.id);
  emitSession(unvisited);
  await page.locator('[data-sidebar-projects] .session-row[data-session="unvisited-session"]').waitFor();
  await seedRecovery(page, 'ash.input.controller-project/unvisited-session', {
    text: 'Saved in a previous visit',
    attachments: [],
  });
  for (const { socket } of subscriptions.values()) fixtureMetadata(socket).sessions.delete(unvisited.id);
  emit({ kind: 'session_deleted', session_id: unvisited.id });
  await waitForRecoveryValue(
    page,
    'ash.input.controller-project/unvisited-session',
    (value) => value === null,
  );
  assert.equal(
    await page.locator('#message-input-preview').inputValue(),
    'Restored through preview',
    'Deleting an unvisited session clears its saved input without changing the visible session',
  );
  const pendingCreation = makeTurnSession('pending-creation', project.id);
  emitSession(pendingCreation);
  await page.locator('[data-sidebar-projects] .session-row[data-session="pending-creation"]').waitFor();
  await seedRecovery(page, 'ash.create.controller-project', {
    session_id: 'pending-creation',
    project_id: 'controller-project',
    model: 'fixture/default',
    input_item_id: 'pending-input',
    input: { content: [{ kind: 'text', text: 'Pending creation' }] },
  });
  await seedRecovery(page, 'ash.input.controller-project/', {
    text: 'Pending creation',
    attachments: [],
  });
  for (const { socket } of subscriptions.values())
    fixtureMetadata(socket).sessions.delete(pendingCreation.id);
  emit({ kind: 'session_deleted', session_id: pendingCreation.id });
  await waitForRecoveryValue(page, 'ash.create.controller-project', (value) => value === null);
  assert.deepEqual(await readRecoveryValue(page, 'ash.input.controller-project/'), {
    text: 'Pending creation',
    attachments: [],
  });
  await checkLateConfirmationFeedback();
  assert.deepEqual(errors, []);
  console.log(
    'Controller: stale model responses, branch/copy recovery ownership, immediate draft switching, deleted-session attachment isolation and surface-owned confirmation feedback pass',
  );
} catch (error) {
  console.error(await page.locator('body').innerText());
  throw error;
} finally {
  await browser.close();
}
