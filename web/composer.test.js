import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  clickNewSession,
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  textPart,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'composer-project', directory: '/fixture/composer', name: 'Composer', archived: false };
let session = makeSession('composer-session', project.id);
const branch = makeBranch(session.id, null);
const branches = [branch, { ...branch, id: `${session.id}-alternate` }];
let createdSession;
let createStarted = Promise.withResolvers();
let createReply = Promise.withResolvers();
let createdSendStarted = Promise.withResolvers();
let deletingCreation = false;
let createOutcome;
const creationRequests = [];
let currentModel = 'fixture/coding';
const firstModels = Promise.withResolvers();
let registration = 0,
  finishSend,
  finishStop,
  sends = 0,
  stops = 0;
const subscriptions = new Map();
const publish = (event = { kind: 'session', view: session }) => {
  for (const [subscription_id, { socket, scope }] of subscriptions) {
    if (scope.kind !== 'projects')
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'event',
          params: { subscription_id, event },
        }),
      );
  }
};
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
await mockRpc(page, async (call, socket) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 10, instance_id: 'fixture-instance' };
    case 'model/list':
      await firstModels.promise;
      return {
        current: currentModel,
        choices: [
          {
            id: currentModel,
            name: 'A very long provider and model display name',
            provider: 'fixture',
            current: true,
            recent: true,
          },
        ],
      };
    case 'subscription/subscribe': {
      const scope = call.params.scope,
        subscription_id = String(++registration);
      subscriptions.set(subscription_id, { socket, scope });
      return {
        subscription_id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : [session, ...(createdSession ? [createdSession] : [])],
          messages: [],
          branches: scope.kind === 'session' && scope.session_id === session.id ? branches : [],
        },
      };
    }
    case 'subscription/unsubscribe':
      subscriptions.delete(call.params.subscription_id);
      return null;
    case 'session/create':
      creationRequests.push(structuredClone(call.params));
      if (createOutcome === 'Conflict') {
        createStarted.resolve();
        await createReply.promise;
        throw Object.assign(new Error('Creation rejected'), { kind: 'Conflict' });
      }
      createdSession = makeSession(call.params.session_id, project.id);
      publish({ kind: 'session', view: createdSession });
      createStarted.resolve();
      await createReply.promise;
      if (createOutcome) throw Object.assign(new Error('Creation outcome unknown'), { kind: createOutcome });
      if (deletingCreation)
        setTimeout(
          () =>
            publish({
              kind: 'project',
              project: { ...project, name: 'Creation reply delivered' },
            }),
          0,
        );
      return null;
    case 'session/send':
      if (call.params.branch_id === createdSession?.selected_branch_id) {
        createdSendStarted.resolve();
        throw Object.assign(new Error('Send rejected after creation'), { kind: 'Conflict' });
      }
      sends++;
      await new Promise((resolve) => {
        finishSend = resolve;
      });
      session = {
        ...session,
        revision: '2',
        active_message_id: 'active',
        dispatch_enabled: true,
      };
      publish();
      return null;
    case 'session/cancel':
      stops++;
      await new Promise((resolve) => {
        finishStop = resolve;
      });
      session = { ...session, revision: '3', active_message_id: null };
      publish();
      return null;
    default:
      throw new Error(`Unexpected composer RPC: ${call.method}`);
  }
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await clickNewSession(page);
  await page.locator('#message-input').fill('Wait for the model catalog');
  await page.locator('#send').click();
  await page.getByText('模型尚未加载，请稍后重试。', { exact: true }).waitFor();
  assert.equal(creationRequests.length, 0, 'Creating a session waits for a concrete model');
  assert.equal(await page.evaluate(() => localStorage.getItem('ash.create.composer-project')), null);
  firstModels.resolve();
  await page.locator('.model-trigger').waitFor();
  await page.locator('[data-sidebar-projects] .session-row[data-session="composer-session"]').click();
  const branchMenu = page.locator('button[aria-label="会话分支"]');
  await branchMenu.click();
  const options = page.getByRole('listbox', { name: '会话分支', exact: true }).getByRole('option');
  const optionNodes = await options.elementHandles();
  assert.equal(optionNodes.length, 2);
  await options.first().focus();
  for (let wave = 1; wave <= 3; wave++) {
    session = { ...session, title: `Composer update ${wave}` };
    publish();
    await page.locator('#session-title').getByText(session.title, { exact: true }).waitFor();
    assert.equal(
      await branchMenu.getAttribute('aria-expanded'),
      'true',
      'Background header updates keep the menu open',
    );
    assert.ok(
      await optionNodes[0].evaluate((node) => node.isConnected && node === document.activeElement),
      'Unchanged options keep their nodes and keyboard focus',
    );
    assert.ok(await optionNodes[1].evaluate((node) => node.isConnected));
  }
  await options.first().click();
  await page.getByRole('listbox', { name: '会话分支', exact: true }).waitFor({ state: 'hidden' });
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.locator('#message-input').fill('Wrapped draft '.repeat(25));
  await page.setViewportSize({ width: 375, height: 812 });
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  const resized = await page.locator('#message-input').evaluate((input) => ({
    height: input.clientHeight,
    content: input.scrollHeight,
    limit: parseFloat(getComputedStyle(input).maxHeight),
  }));
  assert.ok(
    resized.height >= Math.min(resized.content, resized.limit) - 1,
    `Resizing preserves an appropriately sized draft without another keystroke: ${JSON.stringify(resized)}`,
  );
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.locator('#composer').evaluate((form) => {
    form.style.width = '320px';
  });
  const narrowed = await page.locator('#message-input').evaluate((input) => ({
    height: input.clientHeight,
    content: input.scrollHeight,
    limit: parseFloat(getComputedStyle(input).maxHeight),
  }));
  assert.ok(
    narrowed.height >= Math.min(narrowed.content, narrowed.limit) - 1,
    'Changing the pane width resizes an existing draft without a window resize or input event',
  );
  await page.locator('#composer').evaluate((form) => {
    form.style.width = '';
  });
  for (const theme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: theme });
    for (const viewport of [
      { width: 1440, height: 960 },
      { width: 375, height: 812 },
      { width: 320, height: 812 },
      { width: 812, height: 375 },
    ]) {
      await page.setViewportSize(viewport);
      await page.locator('#message-input').fill('');
      await page.evaluate(
        () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
      );
      const geometry = await page.locator('#composer').evaluate((node) => {
        const input = node.querySelector('textarea'),
          footer = node.querySelector('.composer-footer');
        return {
          line: parseFloat(getComputedStyle(input).lineHeight),
          input: input.getBoundingClientRect().height,
          control: footer.getBoundingClientRect().height,
          send: node.querySelector('#send').getBoundingClientRect().height,
          model: node.querySelector('.model-trigger').getBoundingClientRect().height,
          right: node.getBoundingClientRect().right,
          bottom: node.getBoundingClientRect().bottom,
          overflow: document.documentElement.scrollWidth > innerWidth,
        };
      });
      const lines = viewport.width <= 1050 ? 1 : 2;
      assert.equal(
        geometry.input,
        geometry.line * lines,
        lines === 1 ? 'The phone input is one short line' : 'The desktop input reserves two shorter lines',
      );
      assert.equal(geometry.control, geometry.send, 'The model and actions share the control height');
      assert.equal(geometry.model, geometry.send);
      if (viewport.width <= 700) {
        const stacked = await page.locator('#composer').evaluate((node) => {
          const input = node.querySelector('textarea').getBoundingClientRect();
          const send = node.querySelector('#send').getBoundingClientRect();
          return send.top >= input.bottom - 1;
        });
        assert.ok(stacked, 'Phone controls stay under the one-line input');
      }
      assert.ok(
        geometry.right <= viewport.width && geometry.bottom <= viewport.height && !geometry.overflow,
        'The composer fits with a long model name',
      );
      if (viewport.width <= 1050) {
        assert.ok(geometry.send >= 44, 'Mobile controls retain touch targets');
        assert.ok(
          geometry.line < 28 && geometry.line < geometry.send,
          'Phone text stays shorter than the touch controls',
        );
        await page.evaluate(() => {
          document.documentElement.dataset.keyboard = '';
        });
        assert.equal(
          await page.locator('#composer').evaluate((node) => getComputedStyle(node).marginBottom),
          '0px',
          'An open keyboard leaves no gap under the composer',
        );
        await page.evaluate(() => {
          delete document.documentElement.dataset.keyboard;
        });
      }
    }
  }
  await page.locator('#composer input[type="file"]').setInputFiles({
    name: 'note.rs',
    mimeType: 'text/plain',
    buffer: Buffer.from('fn main() {}'),
  });
  await page.locator('.composer-file').filter({ hasText: 'note.rs' }).waitFor();
  assert.equal(await page.locator('#draft-count').count(), 0, 'The composer does not count characters');
  await page.getByRole('button', { name: '移除 note.rs', exact: true }).click();
  await page.locator('.composer-file').waitFor({ state: 'detached' });
  await page.locator('#message-input').fill('Start working');
  await page.locator('#send').click();
  await page.locator('#send[aria-label="正在发送消息"] .loading-spinner').waitFor();
  assert.equal(await page.locator('#send').isDisabled(), true, 'A pending submission cannot be repeated');
  await page.locator('#message-input').press('Enter');
  assert.equal(sends, 1);
  const messageId = await page.evaluate(
    () => JSON.parse(localStorage.getItem('ash.uncertain.composer-session')).id,
  );
  const accepted = makeMessage(messageId, session.id, [textPart('accepted-text', 'Start working')], {
    role: 'user',
    execution: null,
  });
  publish({ kind: 'message_baseline', range_id: 'fixture-live', message: accepted });
  await page.waitForFunction(async (id) => (await import('/src/store.ts')).facts.messages.has(id), messageId);
  assert.equal(
    await page.locator('#message-input').inputValue(),
    'Start working',
    'An observed input cannot confirm the exact submission identity before the server reply',
  );
  finishSend();
  await page.waitForFunction(
    () =>
      document.querySelector('#message-input').value === '' &&
      document.querySelector('#composer').getAttribute('aria-busy') === 'false',
  );
  await page.locator('#message-input').fill('Start working');
  await page.waitForFunction(
    () =>
      JSON.parse(localStorage.getItem('ash.input.composer-project/composer-session'))?.text ===
      'Start working',
  );
  await page.setViewportSize({ width: 1440, height: 960 });
  await clickNewSession(page);
  await page.locator('#message-input').fill('Next session draft');
  assert.equal(
    await page.evaluate(() => localStorage.getItem('ash.create.composer-project')),
    null,
    'Opening a new-session input does not allocate a session id',
  );
  await page.locator('[data-sidebar-projects] .session-row[data-session="composer-session"]').click();
  publish({ kind: 'message_baseline', range_id: 'fixture-live', message: accepted });
  session = { ...session, title: 'Confirmation replay observed' };
  publish();
  await page.locator('#session-title').getByText(session.title, { exact: true }).waitFor();
  await page.waitForFunction(
    () =>
      document.querySelector('#composer').dataset.phase === 'running' &&
      document.querySelector('#composer').getAttribute('aria-busy') === 'false',
  );
  assert.equal(
    await page.locator('#message-input').inputValue(),
    'Start working',
    'A repeated confirmation push preserves a new draft with identical text after server confirmation',
  );
  assert.equal(
    await page.evaluate(
      () => JSON.parse(localStorage.getItem('ash.input.composer-project/composer-session'))?.text,
    ),
    'Start working',
    'Repeated confirmation also preserves the new persisted draft',
  );
  assert.equal(
    await page.evaluate(() => JSON.parse(localStorage.getItem('ash.input.composer-project/'))?.text),
    'Next session draft',
    'Confirmation of an earlier input preserves the project’s new-session input',
  );
  await clickNewSession(page);
  assert.equal(await page.locator('#message-input').inputValue(), 'Next session draft');
  await page.locator('[data-sidebar-projects] .session-row[data-session="composer-session"]').click();
  await page.locator('#message-input').fill('');
  const running = page.locator('#send[aria-label="停止执行"] .loading-spinner');
  await running.waitFor();
  const groupActions = page.getByRole('button', { name: /^(停止整组|继续整组)$/ });
  assert.equal(await groupActions.count(), 0, 'Running sessions have no group controls');
  assert.equal(await page.locator('#message-input').inputValue(), '');
  assert.equal(
    await running.evaluate((node) => getComputedStyle(node).animationName),
    'spin',
    'Execution displays a rotating indicator',
  );
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await running.evaluate((node) => getComputedStyle(node).animationName), 'none');
  await page.locator('#message-input').fill('Keep this draft');
  await page.getByRole('button', { name: '添加到执行队列', exact: true }).waitFor();
  await page.locator('.composer-stop').click();
  await page.locator('#send[aria-label="正在停止"] .loading-spinner').waitFor();
  assert.equal(stops, 1);
  finishStop();
  await page.locator('#send[aria-label="发送消息"] svg').waitFor();
  assert.equal(await groupActions.count(), 0, 'Cancelling execution does not restore group controls');
  assert.equal(
    await page.locator('#message-input').inputValue(),
    'Keep this draft',
    'Stopping preserves the next draft',
  );
  publish({
    kind: 'message_baseline',
    range_id: 'paused-input-range',
    message: makeMessage('paused-input', session.id, [textPart('paused-text', 'Pending after restart')], {
      role: 'user',
      queue_order: '1',
      queue: { kind: 'queued' },
      execution: null,
    }),
  });
  session = { ...session, revision: '4', queued: 1, dispatch_enabled: false };
  publish();
  await page.getByRole('region', { name: '待执行消息', exact: true }).waitFor();
  assert.equal(await groupActions.count(), 0, 'Paused queues have no group stop or resume controls');
  assert.equal(await page.locator('#message-input').inputValue(), 'Keep this draft');

  await clickNewSession(page);
  await page.locator('#message-input').fill('Original creation input');
  await page.locator('#message-input').evaluate((input) => {
    window.creationInput = input;
  });
  await page.locator('#send').click();
  await createStarted.promise;
  await page.locator('#message-input').fill('Edited while creating');
  await page.waitForFunction(
    () => JSON.parse(localStorage.getItem('ash.input.composer-project/'))?.text === 'Edited while creating',
  );
  const firstCreation = createdSession.id;
  await page.evaluate((id) => {
    const write = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key === `ash.input.composer-project/${id}`)
        throw new DOMException('Storage full', 'QuotaExceededError');
      return write.call(this, key, value);
    };
    window.restoreInputStorage = () => {
      Storage.prototype.setItem = write;
    };
  }, firstCreation);
  createReply.resolve();
  await page.getByText('无法保存本次操作身份，请检查浏览器存储后重试。', { exact: true }).waitFor();
  assert.equal(
    await page.evaluate(() => JSON.parse(localStorage.getItem('ash.input.composer-project/')).text),
    'Edited while creating',
    'A failed storage transfer preserves the original input',
  );
  assert.equal(
    await page.evaluate(() => JSON.parse(localStorage.getItem('ash.create.composer-project')).session_id),
    firstCreation,
    'A failed storage transfer preserves the creation request for retry',
  );
  await page.locator(`[data-sidebar-projects] .session-row[data-session="${firstCreation}"]`).click();
  assert.deepEqual(
    errors,
    [],
    'Navigation after a storage failure reports the error without escaping the controller',
  );
  assert.ok(
    await page.evaluate(async (id) => {
      const { actions } = await import('/src/actions.ts');
      return actions.previewSession(id) === null;
    }, firstCreation),
    'A failed preview leaves the current pane in place',
  );
  assert.deepEqual(errors, [], 'A failed preview never enters the render pipeline');
  assert.equal(await page.locator('#message-input-preview').count(), 0);
  assert.equal(await page.locator('#message-input').inputValue(), 'Edited while creating');
  for (const path of [`/sessions/${firstCreation}`, `/board/sessions/${firstCreation}`]) {
    await page.locator('#dismiss-notice').click();
    await page.evaluate((path) => {
      history.pushState(history.state, '', path);
      window.dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
    }, path);
    await page.getByText('无法保存本次操作身份，请检查浏览器存储后重试。', { exact: true }).waitFor();
    await page.waitForURL('**/projects/composer-project', { timeout: 3000 });
    assert.equal(
      await page.locator('#message-input').inputValue(),
      'Edited while creating',
      'A rejected history navigation keeps the address and current input together',
    );
  }
  await page.evaluate(() => window.restoreInputStorage());
  await page.locator('#send').click();
  await page.getByText('Send rejected after creation', { exact: true }).waitFor();
  assert.equal(
    createdSession.id,
    firstCreation,
    'Retry after a storage failure keeps the same server session',
  );
  assert.ok(
    await page.locator('#message-input').evaluate((input) => input === window.creationInput),
    'Creation preserves the existing input DOM node',
  );
  assert.equal(await page.locator('#message-input').inputValue(), 'Edited while creating');
  assert.equal(
    await page.evaluate(
      (id) => JSON.parse(localStorage.getItem(`ash.input.composer-project/${id}`))?.text,
      createdSession.id,
    ),
    'Edited while creating',
    'Creation preserves the same persisted draft, including edits made during the request',
  );
  assert.equal(
    await page.evaluate(() => localStorage.getItem('ash.create.composer-project')),
    null,
    'Creation clears its request identity before sending',
  );
  await clickNewSession(page);
  assert.equal(
    await page.locator('#message-input').inputValue(),
    '',
    'New session starts a separate empty draft after a send failure',
  );
  assert.equal(await page.evaluate(() => localStorage.getItem('ash.create.composer-project')), null);
  assert.equal(await page.evaluate(() => localStorage.getItem('ash.input.composer-project/')), null);
  await page.locator(`[data-sidebar-projects] .session-row[data-session="${createdSession.id}"]`).click();
  assert.equal(await page.locator('#message-input').inputValue(), 'Edited while creating');

  createStarted = Promise.withResolvers();
  createReply = Promise.withResolvers();
  createdSendStarted = Promise.withResolvers();
  await clickNewSession(page);
  await page.locator('#message-input').fill('Send in background');
  await page.locator('#send').click();
  await createStarted.promise;
  const backgroundSession = createdSession.id;
  await page.locator('[data-sidebar-projects] .session-row[data-session="composer-session"]').click();
  createReply.resolve();
  let sendDeadline;
  try {
    await Promise.race([
      createdSendStarted.promise,
      new Promise((_, reject) => {
        sendDeadline = setTimeout(
          () => reject(new Error('Switching panes aborted the submitted input')),
          5000,
        );
      }),
    ]);
  } finally {
    clearTimeout(sendDeadline);
  }
  assert.equal(await page.locator('#message-input').inputValue(), 'Keep this draft');
  assert.equal(
    await page.locator('[data-sidebar-projects] .session-row.selected').getAttribute('data-session'),
    session.id,
  );
  assert.equal(
    await page.evaluate(
      (id) => JSON.parse(localStorage.getItem(`ash.input.composer-project/${id}`))?.text,
      backgroundSession,
    ),
    'Send in background',
    'Background send failure preserves its own draft',
  );

  createStarted = Promise.withResolvers();
  createReply = Promise.withResolvers();
  await clickNewSession(page);
  await page.locator('#message-input').fill('Open the session before its creation reply');
  await page.locator('#send').click();
  await createStarted.promise;
  const earlySession = createdSession.id;
  await page.locator(`[data-sidebar-projects] .session-row[data-session="${earlySession}"]`).click();
  await page.waitForURL(`**/sessions/${earlySession}`);
  await clickNewSession(page);
  await page.locator('#message-input').fill('The next project input');
  createReply.resolve();
  await page.waitForFunction(async (id) => {
    const { sessionViews } = await import('/src/session-view.ts');
    return sessionViews.get(id)?.inflight.send === null;
  }, earlySession);
  assert.equal(
    new URL(page.url()).pathname,
    '/projects/composer-project',
    'Completing an already opened creation never navigates away from the next project input',
  );
  assert.equal(await page.locator('#message-input').inputValue(), 'The next project input');
  await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pagehide')));
  assert.equal(
    await page.evaluate(() => JSON.parse(localStorage.getItem('ash.input.composer-project/')).text),
    'The next project input',
    'A late creation reply cannot remove the next project input from storage',
  );
  assert.equal(
    await page.evaluate(
      (id) => JSON.parse(localStorage.getItem(`ash.input.composer-project/${id}`)).text,
      earlySession,
    ),
    'Open the session before its creation reply',
  );
  await page.locator('#message-input').fill('');

  createStarted = Promise.withResolvers();
  createReply = Promise.withResolvers();
  createOutcome = 'OutcomeUnknown';
  await clickNewSession(page);
  await page.locator('#message-input').fill('Retry the same creation');
  await clickNewSession(page);
  assert.equal(
    await page.locator('#message-input').inputValue(),
    'Retry the same creation',
    'Repeatedly opening new session returns to the same project input',
  );
  await page.locator('#send').click();
  await createStarted.promise;
  const retryId = createdSession.id;
  createReply.resolve();
  await page.getByText('Creation outcome unknown', { exact: true }).waitFor();
  assert.equal(
    await page.evaluate(() => JSON.parse(localStorage.getItem('ash.create.composer-project')).session_id),
    retryId,
  );
  currentModel = 'fixture/changed';
  await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    await actions.refreshModels();
  });
  await page.waitForFunction(
    async () => (await import('/src/store.ts')).ui.models?.current === 'fixture/changed',
  );
  assert.equal(
    await page.locator('.model-trigger').isDisabled(),
    true,
    'An unresolved creation keeps its submitted model fixed',
  );
  await page.locator('.model-trigger').filter({ hasText: 'fixture/coding' }).waitFor();
  assert.match(
    await page.locator('.model-trigger').innerText(),
    /fixture\/coding/,
    'The model displayed during recovery matches the pending creation request',
  );
  await page.evaluate(async () => {
    const { actions } = await import('/src/actions.ts');
    const { ui } = await import('/src/store.ts');
    await actions.selectModel('fixture/changed', { paneId: 'primary', view: ui.opened });
  });
  createOutcome = undefined;
  await clickNewSession(page);
  assert.equal(await page.locator('#message-input').inputValue(), 'Retry the same creation');
  await page.locator('#send').click();
  await page.getByText('Send rejected after creation', { exact: true }).waitFor();
  assert.equal(creationRequests.at(-1).session_id, retryId);
  assert.deepEqual(
    creationRequests.at(-1),
    creationRequests.at(-2),
    'Creation retries preserve the complete request even after the default model changes',
  );
  assert.equal(await page.evaluate(() => localStorage.getItem('ash.create.composer-project')), null);

  createStarted = Promise.withResolvers();
  createReply = Promise.withResolvers();
  createOutcome = 'Conflict';
  await clickNewSession(page);
  await page.locator('#message-input').fill('Correct a rejected creation');
  assert.equal(
    await page.locator('.model-trigger').isDisabled(),
    false,
    'A new project input can select its model after creation completes',
  );
  await page.locator('#send').click();
  await createStarted.promise;
  const rejectedId = creationRequests.at(-1).session_id;
  createReply.resolve();
  await page.getByText('Creation rejected', { exact: true }).waitFor();
  assert.equal(
    await page.evaluate(() => localStorage.getItem('ash.create.composer-project')),
    null,
    'A definitive creation rejection releases its request identity',
  );
  assert.equal(await page.locator('#message-input').inputValue(), 'Correct a rejected creation');
  createOutcome = undefined;
  await page.locator('#send').click();
  await page.getByText('Send rejected after creation', { exact: true }).waitFor();
  assert.notEqual(
    creationRequests.at(-1).session_id,
    rejectedId,
    'A corrected creation starts a new request after a definitive rejection',
  );

  createStarted = Promise.withResolvers();
  createReply = Promise.withResolvers();
  deletingCreation = true;
  await clickNewSession(page);
  await page.locator('#message-input').fill('Delete during creation');
  await page.locator('#send').click();
  await createStarted.promise;
  await page.locator(`[data-sidebar-projects] .session-row[data-session="${createdSession.id}"]`).waitFor();
  publish({ kind: 'session_deleted', session_id: createdSession.id });
  await page
    .locator(`[data-sidebar-projects] .session-row[data-session="${createdSession.id}"]`)
    .waitFor({ state: 'detached' });
  createReply.resolve();
  await page.locator('.project-name').filter({ hasText: 'Creation reply delivered' }).waitFor();
  assert.equal(
    await page.evaluate((id) => localStorage.getItem(`ash.input.composer-project/${id}`), createdSession.id),
    null,
    'A late creation reply cannot recreate storage for a deleted session',
  );
  assert.equal(await page.evaluate(() => localStorage.getItem('ash.create.composer-project')), null);
  await page.locator('#composer').waitFor({ state: 'hidden' });
  assert.deepEqual(errors, []);
  console.log(
    'Desktop keeps two shorter input lines, phones use one, touch targets stay reachable, and light/dark layout, send/execution spinners, reduced motion and draft-preserving stop pass',
  );
} finally {
  await browser.close();
}
