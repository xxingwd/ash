import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeSession, mockRpc, waitForApp, clickNewSession } from './test-helpers.js';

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
const sessions = [
  makeSession('session-a', project.id, { model: 'fixture/a', title: 'Session A' }),
  makeSession('session-b', project.id, { model: 'fixture/b', title: 'Session B' }),
];
const subscriptions = new Map();
let registration = 0,
  delayModels = false,
  finishModels,
  finishBranch,
  finishCopy,
  copyOutcome;
let copyStarted;
const modelStarted = Promise.withResolvers();
const branchStarted = Promise.withResolvers();
function emit(event) {
  for (const [subscription_id, { socket, scope }] of subscriptions)
    if (scope.kind === 'projects' || scope.kind === 'session')
      socket.send(JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id, event } }));
}
await page.addInitScript(
  ({ project, sessions }) => {
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: sessions[0].id }));
    for (const session of sessions)
      localStorage.setItem(
        `ash.branch.${session.id}`,
        JSON.stringify({
          action: 'select',
          target: session.selected_branch_id,
          params: { session_id: session.id, branch_id: session.selected_branch_id, expected_revision: '1' },
        }),
      );
  },
  { project, sessions },
);
await mockRpc(page, async (call, socket) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 10, instance_id: 'fixture-instance' };
    case 'subscription/subscribe': {
      const scope = call.params.scope,
        subscription_id = String(++registration);
      subscriptions.set(subscription_id, { socket, scope });
      return {
        subscription_id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : sessions,
          messages: [],
          branches: [],
        },
      };
    }
    case 'subscription/unsubscribe':
      subscriptions.delete(call.params.subscription_id);
      return null;
    case 'model/list': {
      const current = call.params.current || 'fixture/default';
      if (delayModels) {
        delayModels = false;
        await new Promise((resolve) => {
          finishModels = resolve;
          modelStarted.resolve();
        });
      }
      return {
        current,
        choices: ['fixture/a', 'fixture/b', 'fixture/default'].map((id) => ({
          id,
          name: `${current}:${id}`,
          provider: 'fixture',
          current: id === current,
          recent: true,
        })),
      };
    }
    case 'branch/select':
      await new Promise((resolve) => {
        finishBranch = resolve;
        branchStarted.resolve();
      });
      return {
        snapshot: {
          scope: { kind: 'session', session_id: 'session-a' },
          projects: [],
          sessions,
          messages: [],
          branches: [],
        },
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
  assert.ok(
    (await model.textContent()).includes('fixture/default:fixture/b'),
    'A global model catalog update preserves the current session model selection',
  );
  emit({ kind: 'session', view: { ...sessions[1], model: 'fixture/a', revision: '2' } });
  await model.filter({ hasText: 'fixture/default:fixture/a' }).waitFor();
  emit({ kind: 'session', view: { ...sessions[1], revision: '3' } });
  await model.filter({ hasText: 'fixture/default:fixture/b' }).waitFor();
  finishBranch();
  await page.waitForFunction(() => localStorage.getItem('ash.branch.session-a') === null);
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
    await page.locator(`.session-row[data-session="${source}"]`).click({ button: 'right' });
    await page.locator('[data-menu-action="copy-session"]').click();
    await copyStarted.promise;
    emit({ kind: 'session', view: sessions[1] });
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
      await page.locator(`.session-row[data-session="${source}"]`).click();
      await page.getByRole('button', { name: '确认上次复制结果', exact: true }).waitFor();
    }
    assert.equal(
      await page.getByRole('button', { name: '确认上次复制结果', exact: true }).count(),
      copyOutcome === 'OutcomeUnknown' ? 1 : 0,
      'Only uncertain copy outcomes need confirmation',
    );
    assert.equal(
      await page.evaluate((source) => localStorage.getItem(`ash.copy.${source}`) !== null, source),
      copyOutcome === 'OutcomeUnknown',
      'Known copy failures remove their saved request identity',
    );
    if (source !== 'session-b') await page.locator('.session-row[data-session="session-b"]').click();
  }

  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  const typing = await page.evaluate(() => {
    const original = {
      write: Storage.prototype.setItem,
      frame: window.requestAnimationFrame,
    };
    const measured = { writes: 0, frames: 0 };
    const observer = new MutationObserver(() => {});
    for (const element of document.querySelectorAll('.conversation-header,.model-select,.session-row'))
      observer.observe(element, { subtree: true, childList: true, attributes: true, characterData: true });
    Storage.prototype.setItem = function (key, value) {
      if (key.startsWith('ash.input.')) measured.writes++;
      return original.write.call(this, key, value);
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
      Storage.prototype.setItem = original.write;
      window.requestAnimationFrame = original.frame;
    }
  });
  console.log('Typing work for 80 input events:', typing);
  assert.equal(typing.unrelatedChanges, 0, 'Typing preserves session navigation, heading and model controls');
  assert.equal(typing.writes, 0, 'Draft persistence stays outside the input event');
  assert.equal(typing.frames, 0, 'Typing does not schedule custom textarea resize work');
  await page.waitForFunction(
    () => JSON.parse(localStorage.getItem('ash.input.controller-project/session-b'))?.text === 'x'.repeat(80),
  );
  await page.locator('#message-input').fill('Save before leaving');
  await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pagehide')));
  assert.equal(
    await page.evaluate(
      () => JSON.parse(localStorage.getItem('ash.input.controller-project/session-b')).text,
    ),
    'Save before leaving',
    'Leaving the page flushes the latest draft before its debounce expires',
  );

  await page.locator('#message-input').fill('Draft B');
  await page.locator('.session-row[data-session="session-a"]').click();
  await page.locator('#message-input').fill('Draft A');
  await page.locator('.session-row[data-session="session-b"]').click();
  await page.waitForFunction(() => document.querySelector('#message-input').value === 'Draft B');
  await page.evaluate(async () => {
    document.querySelector('.session-row[data-session="session-a"]').click();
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
  await page.locator('.session-row[data-session="session-b"]').click();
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
  emit({ kind: 'session_deleted', session_id: 'session-b' });
  await page.locator('#composer').waitFor({ state: 'hidden' });
  await page.waitForTimeout(250);
  assert.equal(
    await page.evaluate(() => localStorage.getItem('ash.input.controller-project/session-b')),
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
  await page.evaluate(() =>
    localStorage.setItem(
      'ash.input.controller-project/session-a',
      JSON.stringify({
        text: 'Restored through preview',
        attachments: [],
      }),
    ),
  );
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/board/sessions/session-a`);
  await waitForApp(page);
  await page.locator('#message-input-preview').waitFor();
  assert.equal(
    await page.locator('#message-input-preview').inputValue(),
    'Restored through preview',
    'Direct board entry restores the same persisted draft as formal session navigation',
  );
  const unvisited = makeSession('unvisited-session', project.id);
  emit({ kind: 'session', view: unvisited });
  await page.locator('.session-row[data-session="unvisited-session"]').waitFor();
  await page.evaluate(() =>
    localStorage.setItem(
      'ash.input.controller-project/unvisited-session',
      JSON.stringify({
        text: 'Saved in a previous visit',
        attachments: [],
      }),
    ),
  );
  emit({ kind: 'session_deleted', session_id: unvisited.id });
  await page.waitForFunction(
    () => localStorage.getItem('ash.input.controller-project/unvisited-session') === null,
  );
  assert.equal(
    await page.locator('#message-input-preview').inputValue(),
    'Restored through preview',
    'Deleting an unvisited session clears its saved input without changing the visible session',
  );
  const pendingCreation = makeSession('pending-creation', project.id);
  emit({ kind: 'session', view: pendingCreation });
  await page.locator('.session-row[data-session="pending-creation"]').waitFor();
  await page.evaluate(() => {
    localStorage.setItem(
      'ash.create.controller-project',
      JSON.stringify({
        session_id: 'pending-creation',
        project_id: 'controller-project',
        model: 'fixture/default',
      }),
    );
    localStorage.setItem(
      'ash.input.controller-project/',
      JSON.stringify({ text: 'Pending creation', attachments: [] }),
    );
  });
  emit({ kind: 'session_deleted', session_id: pendingCreation.id });
  await page.waitForFunction(
    () =>
      localStorage.getItem('ash.create.controller-project') === null &&
      localStorage.getItem('ash.input.controller-project/') === null,
  );
  assert.deepEqual(errors, []);
  console.log(
    'Controller: stale model responses, branch/copy recovery ownership, immediate draft switching and deleted-session attachment isolation pass',
  );
} catch (error) {
  console.error(await page.locator('body').innerText());
  throw error;
} finally {
  await browser.close();
}
