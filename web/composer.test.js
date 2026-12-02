import { notifyChange, fixtureMetadata } from './test-fixtures/rpc.js';
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  clickNewSession,
  makeTurnSession,
  mockTurnRpc,
  turnFixture,
  waitForApp,
  readRecoveryValue,
  waitForRecoveryValue,
  failRecoveryWrites,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'composer-project', directory: '/fixture/composer', name: 'Composer', archived: false };
let session = makeTurnSession('composer-session', project.id);
const branch = { id: session.selected_branch_id, session_id: session.id, fork: null, head: null };
const branches = [branch, { ...branch, id: `${session.id}-alternate` }];
let createdSession;
let createStarted = Promise.withResolvers();
let createReply = Promise.withResolvers();
let createdSendStarted = Promise.withResolvers();
let createOutcome;
let observeLateReply = false;
const lateReply = Promise.withResolvers();
const creationRequests = [];
let currentModel = 'fixture/coding';
const firstModels = Promise.withResolvers();
let finishSend,
  finishStop,
  sends = 0,
  stops = 0;
const subscriptions = new Map();
let queued = [];
const publish = (event) => {
  for (const [scopeKey, { socket, scope }] of subscriptions) {
    if (scope.kind !== 'projects') notifyChange(socket, scopeKey, event);
  }
};
const publishSession = (view = session) => {
  for (const { socket } of subscriptions.values()) fixtureMetadata(socket).sessions.set(view.id, view);
  publish({ kind: 'session_changed', session_id: view.id });
};
await mockTurnRpc(
  page,
  async (call, socket, rpcState) => {
    switch (call.method) {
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
          scopeKey = JSON.stringify(scope);
        subscriptions.set(scopeKey, { socket, scope });
        const fixture = turnFixture(scope, [project], [session, ...(createdSession ? [createdSession] : [])]);
        if (scope.kind === 'session' && scope.session_id === session.id) fixture.branches = branches;
        rpcState.seed(fixture);
        return null;
      }
      case 'subscription/unsubscribe':
        subscriptions.delete(JSON.stringify(call.params.scope));
        return null;
      case 'session/queue':
        return {
          branch_id: call.params.branch_id,
          after: call.params.after ?? null,
          turns: queued.map(({ turn }) => turn),
          items: queued.map(({ item }) => item),
          next: null,
        };
      case 'session/start':
        creationRequests.push(structuredClone(call.params));
        if (createOutcome === 'Conflict') {
          createStarted.resolve();
          await createReply.promise;
          throw Object.assign(new Error('Creation rejected'), { kind: 'Conflict' });
        }
        createdSession = makeTurnSession(call.params.session_id, project.id);
        const branchId = createdSession.selected_branch_id;
        publishSession(createdSession);
        createStarted.resolve();
        await createReply.promise;
        if (createOutcome)
          throw Object.assign(new Error('Creation outcome unknown'), { kind: createOutcome });
        if (observeLateReply) {
          const send = socket.send.bind(socket);
          socket.send = (raw) => {
            send(raw);
            if (JSON.parse(raw).id === call.id) {
              socket.send = send;
              lateReply.resolve();
            }
          };
        }
        createdSendStarted.resolve();
        return {
          session_id: call.params.session_id,
          branch_id: branchId,
          input_item_id: call.params.input_item_id,
        };
      case 'session/send':
        sends++;
        await new Promise((resolve) => {
          finishSend = resolve;
        });
        session = {
          ...session,
          revision: '2',
          active_turn_id: 'active',
          dispatch_enabled: true,
        };
        publishSession();
        return null;
      case 'session/cancel':
        stops++;
        await new Promise((resolve) => {
          finishStop = resolve;
        });
        session = { ...session, revision: '3', active_turn_id: null };
        publishSession();
        return null;
      default:
        throw new Error(`Unexpected composer RPC: ${call.method}`);
    }
  },
  { queue: true },
);
await page.addInitScript(
  ({ session }) => localStorage.setItem('ash.last-session', JSON.stringify({ id: session.id })),
  { session },
);
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await clickNewSession(page);
  await page.locator('#message-input').fill('Wait for the model catalog');
  await page.locator('#send').click();
  await page.getByText('模型尚未加载，请稍后重试。', { exact: true }).waitFor();
  assert.equal(creationRequests.length, 0, 'Creating a session waits for a concrete model');
  assert.equal(await readRecoveryValue(page, 'ash.create.composer-project'), null);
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
    publishSession();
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
  const messageId = (await readRecoveryValue(page, 'ash.uncertain.composer-session')).id;
  const accepted = {
    id: messageId,
    turn_id: 'active',
    position: 0,
    durability: 'confirmed',
    body: {
      kind: 'message',
      source: { kind: 'user' },
      content: [{ kind: 'text', text: 'Start working', truncated: false }],
      submission: {
        original_branch_id: branch.id,
        original_mode: 'followup',
        queue_order: '1',
        created_at: session.created_at,
      },
      reply_to: null,
      has_detail: false,
    },
  };
  const acceptedTurn = {
    id: 'active',
    session_id: session.id,
    branch_id: branch.id,
    created_at: session.created_at,
    state: { kind: 'pending', first_item: messageId },
    has_output: false,
  };
  queued = [{ item: accepted, turn: acceptedTurn }];
  publish({ kind: 'queue_changed', session_id: session.id });
  await page.getByText('Start working', { exact: true }).first().waitFor();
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
  await waitForRecoveryValue(
    page,
    'ash.input.composer-project/composer-session',
    (value) => value?.text === 'Start working',
  );
  await page.setViewportSize({ width: 1440, height: 960 });
  await clickNewSession(page);
  await page.locator('#message-input').fill('Next session draft');
  assert.equal(
    await readRecoveryValue(page, 'ash.create.composer-project'),
    null,
    'Opening a new-session input does not allocate a session id',
  );
  await page.locator('[data-sidebar-projects] .session-row[data-session="composer-session"]').click();
  publish({ kind: 'queue_changed', session_id: session.id });
  session = { ...session, title: 'Confirmation replay observed' };
  publishSession();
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
    (await readRecoveryValue(page, 'ash.input.composer-project/composer-session'))?.text,
    'Start working',
    'Repeated confirmation also preserves the new persisted draft',
  );
  assert.equal(
    (await readRecoveryValue(page, 'ash.input.composer-project/'))?.text,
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
  const paused = {
    ...accepted,
    id: 'paused-input',
    turn_id: 'paused-turn',
    body: {
      ...accepted.body,
      content: [{ kind: 'text', text: 'Pending after restart', truncated: false }],
      submission: { ...accepted.body.submission, queue_order: '2' },
    },
  };
  queued = [
    {
      item: paused,
      turn: { ...acceptedTurn, id: 'paused-turn', state: { kind: 'pending', first_item: paused.id } },
    },
  ];
  publish({ kind: 'queue_changed', session_id: session.id });
  session = { ...session, revision: '4', queued: 1, dispatch_enabled: false };
  publishSession();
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
  await waitForRecoveryValue(
    page,
    'ash.input.composer-project/',
    (value) => value?.text === 'Edited while creating',
  );
  const firstCreation = createdSession.id;
  await failRecoveryWrites(page, `ash.input.composer-project/${firstCreation}`);
  createReply.resolve();
  await page
    .getByText('本地恢复存储不可用，操作未完成；请保留当前页面并检查浏览器存储权限。', { exact: true })
    .waitFor();
  assert.equal(
    (await readRecoveryValue(page, 'ash.input.composer-project/')).text,
    'Edited while creating',
    'A failed storage transfer preserves the original input',
  );
  assert.equal(
    (await readRecoveryValue(page, 'ash.create.composer-project')).session_id,
    firstCreation,
    'A failed storage transfer preserves the creation request for retry',
  );
  assert.equal(await page.locator('#message-input').inputValue(), 'Edited while creating');
  await page.evaluate(() => window.restoreInputStorage());
  await page.locator('#send').click();
  await page.waitForURL(`**/sessions/${firstCreation}`);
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
    (await readRecoveryValue(page, `ash.input.composer-project/${createdSession.id}`))?.text,
    'Edited while creating',
    'Creation preserves the same persisted draft, including edits made during the request',
  );
  assert.equal(
    await readRecoveryValue(page, 'ash.create.composer-project'),
    null,
    'Creation clears its request identity after acknowledgement',
  );
  await clickNewSession(page);
  assert.equal(
    await page.locator('#message-input').inputValue(),
    '',
    'New session starts a separate empty draft after a successful start',
  );
  assert.equal(await readRecoveryValue(page, 'ash.create.composer-project'), null);
  assert.equal(await readRecoveryValue(page, 'ash.input.composer-project/'), null);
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
    await readRecoveryValue(page, `ash.input.composer-project/${backgroundSession}`),
    null,
    'A successful background start clears its submitted draft',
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
  await page.locator('#message-input').fill('Independent session draft');
  await waitForRecoveryValue(
    page,
    `ash.input.composer-project/${earlySession}`,
    (value) => value?.text === 'Independent session draft',
  );
  await clickNewSession(page);
  await page.locator('#message-input').fill('The next project input');
  await waitForRecoveryValue(
    page,
    'ash.input.composer-project/',
    (value) => value?.text === 'The next project input',
  );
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
    (await readRecoveryValue(page, 'ash.input.composer-project/')).text,
    'The next project input',
    'A late creation reply cannot remove the next project input from storage',
  );
  assert.equal(
    (await readRecoveryValue(page, `ash.input.composer-project/${earlySession}`))?.text,
    'Independent session draft',
    'The acknowledged start does not overwrite an independently opened session draft',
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
  assert.equal((await readRecoveryValue(page, 'ash.create.composer-project')).session_id, retryId);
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
    const { projectViews } = await import('/src/session-view.ts');
    await actions.selectModel('fixture/changed', {
      paneId: 'primary',
      view: projectViews.get('composer-project'),
    });
  });
  createOutcome = undefined;
  await clickNewSession(page);
  assert.equal(await page.locator('#message-input').inputValue(), 'Retry the same creation');
  await page.locator('#send').click();
  await page.waitForURL(`**/sessions/${retryId}`);
  assert.equal(creationRequests.at(-1).session_id, retryId);
  assert.deepEqual(
    creationRequests.at(-1),
    creationRequests.at(-2),
    'Creation retries preserve the complete request even after the default model changes',
  );
  assert.equal(await readRecoveryValue(page, 'ash.create.composer-project'), null);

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
    await readRecoveryValue(page, 'ash.create.composer-project'),
    null,
    'A definitive creation rejection releases its request identity',
  );
  assert.equal(await page.locator('#message-input').inputValue(), 'Correct a rejected creation');
  createOutcome = undefined;
  await page.locator('#send').click();
  await page.waitForURL('**/sessions/*');
  assert.equal(new URL(page.url()).pathname, `/sessions/${creationRequests.at(-1).session_id}`);
  assert.notEqual(
    creationRequests.at(-1).session_id,
    rejectedId,
    'A corrected creation starts a new request after a definitive rejection',
  );

  createStarted = Promise.withResolvers();
  createReply = Promise.withResolvers();
  await clickNewSession(page);
  const projectInput = page.locator('#message-input');
  await projectInput.fill('Delete during creation');
  await page.locator('#send').click();
  await createStarted.promise;
  await projectInput.fill('Keep the newer project draft');
  const inputNode = await projectInput.elementHandle();
  await waitForRecoveryValue(
    page,
    'ash.input.composer-project/',
    (value) => value?.text === 'Keep the newer project draft',
  );
  const deletedStartId = createdSession.id;
  createdSession = undefined;
  for (const { socket } of subscriptions.values()) fixtureMetadata(socket).sessions.delete(deletedStartId);
  publish({ kind: 'session_deleted', session_id: deletedStartId });
  await waitForRecoveryValue(page, 'ash.create.composer-project', (value) => value === null);
  await page.waitForFunction(() => document.querySelector('#send')?.disabled === false);
  observeLateReply = true;
  createReply.resolve();
  await lateReply.promise;
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(
    await readRecoveryValue(page, `ash.input.composer-project/${deletedStartId}`),
    null,
    'A late creation reply cannot recreate storage for a deleted session',
  );
  assert.equal(await projectInput.inputValue(), 'Keep the newer project draft');
  assert.ok(
    await inputNode.evaluate((node) => node.isConnected && node === document.querySelector('#message-input')),
  );
  assert.notEqual(new URL(page.url()).pathname, `/sessions/${deletedStartId}`);
  await page.reload();
  await waitForApp(page);
  await clickNewSession(page);
  assert.equal(await projectInput.inputValue(), 'Keep the newer project draft');
  assert.deepEqual(errors, []);
  console.log(
    'Desktop keeps two shorter input lines, phones use one, touch targets stay reachable, and light/dark layout, send/execution spinners, reduced motion and draft-preserving stop pass',
  );
} finally {
  await browser.close();
}
