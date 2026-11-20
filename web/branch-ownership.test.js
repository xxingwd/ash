import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { chromium } from 'playwright';
import {
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  readRecoveryValue,
  rpcCall,
  textPart,
  waitForApp,
  waitForRecoveryValue,
} from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const api = process.env.ASH_WEB_API_URL || base;
const realDirectory = process.env.ASH_WEB_TEST_PROJECT;
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const project = {
  id: 'branch-owner-project',
  directory: '/fixture/branch-owner',
  name: 'Branch ownership',
  archived: false,
};
const sessions = [
  makeSession('session-a', project.id, { title: 'Session A' }),
  makeSession('session-b', project.id, { title: 'Session B' }),
];
const messages = sessions.map((session) =>
  makeMessage(`${session.id}-reply`, session.id, [
    textPart(`${session.id}-text`, `${session.title} conversation`),
  ]),
);
const branches = sessions.map((session, index) => makeBranch(session.id, messages[index].id));
const pending = (session) => ({
  action: 'select',
  target: session.selected_branch_id,
  params: {
    session_id: session.id,
    branch_id: session.selected_branch_id,
    expected_revision: session.revision,
  },
});
const snapshot = (scope) => ({
  scope,
  projects: scope.kind === 'projects' ? [project] : [],
  sessions:
    scope.kind === 'session' || (scope.kind === 'project' && scope.project_id === project.id) ? sessions : [],
  messages:
    scope.kind === 'session' ? messages.filter((message) => message.session_id === scope.session_id) : [],
  branches:
    scope.kind === 'session' ? branches.filter((branch) => branch.session_id === scope.session_id) : [],
});

async function check(delivery) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [],
    calls = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const started = Promise.withResolvers(),
    response = Promise.withResolvers();
  let registration = 0;
  await page.addInitScript(
    ({ project, sessions }) => {
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: sessions[0].id }));
      localStorage.setItem(
        `ash.input.${project.id}/${sessions[0].id}`,
        JSON.stringify({ text: 'Draft A unsent', attachments: [] }),
      );
      localStorage.setItem(
        `ash.input.${project.id}/${sessions[1].id}`,
        JSON.stringify({ text: 'Draft B unsent', attachments: [] }),
      );
      for (const session of sessions)
        localStorage.setItem(
          `ash.branch.${session.id}`,
          JSON.stringify({
            action: 'select',
            target: session.selected_branch_id,
            params: {
              session_id: session.id,
              branch_id: session.selected_branch_id,
              expected_revision: session.revision,
            },
          }),
        );
    },
    { project, sessions },
  );
  await mockRpc(page, async (call) => {
    calls.push(call.method);
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 15, instance_id: 'branch-owner-fixture' };
      case 'model/list':
        return { current: 'fixture/coding', choices: [] };
      case 'subscription/subscribe': {
        const subscription_id = String(++registration);
        return { subscription_id, snapshot: snapshot(call.params.scope) };
      }
      case 'subscription/unsubscribe':
        return null;
      case 'branch/select':
        started.resolve(call.params);
        await response.promise;
        if (delivery === 'failure') throw Object.assign(new Error('Branch rejected'), { kind: 'Conflict' });
        return { snapshot: snapshot({ kind: 'session', session_id: 'session-a' }), draft: null };
      default:
        throw new Error(`Unexpected branch ownership RPC: ${call.method}`);
    }
  });
  try {
    await page.goto(base);
    await waitForApp(page);
    const confirm = page.getByRole('button', { name: '确认上次分支结果', exact: true });
    await confirm.waitFor();
    assert.equal(await page.locator('#message-input').inputValue(), 'Draft A unsent');
    await confirm.click();
    assert.equal((await started.promise).branch_id, sessions[0].selected_branch_id);

    await page.locator('[data-sidebar-projects] .session-row[data-session="session-b"]').click();
    await page.waitForFunction(() => document.querySelector('#session-title')?.textContent === 'Session B');
    await page.waitForFunction(() => document.querySelector('#message-input')?.value === 'Draft B unsent');
    await page.locator('#message-input').fill('Draft B unsent');
    await waitForRecoveryValue(
      page,
      `ash.input.${project.id}/session-b`,
      (value) => value?.text === 'Draft B unsent',
    );
    await confirm.waitFor();
    assert.equal(await page.locator('#message-input').inputValue(), 'Draft B unsent');

    const sessionViewUrl = await page.evaluate(
      () =>
        performance
          .getEntriesByType('resource')
          .map((entry) => entry.name)
          .find((name) => new URL(name).pathname === '/src/session-view.ts') ?? '/src/session-view.ts',
    );
    const pendingB = await readRecoveryValue(page, 'ash.branch.session-b');
    assert.deepEqual(pendingB, pending(sessions[1]));
    const draftB = await readRecoveryValue(page, `ash.input.${project.id}/session-b`);
    const subscriptions = calls.filter((method) => method === 'subscription/subscribe').length;
    const before = await page.evaluate(async (url) => {
      const { sessionViews } = await import(url);
      const view = sessionViews.get('session-b');
      window.branchOwnership = {
        view,
        pending: view.pendingBranch,
        input: document.querySelector('#message-input'),
        composer: document.querySelector('#composer'),
        conversation: document.querySelector('#conversation'),
        confirm: [...document.querySelectorAll('button')].find(
          (button) => button.textContent === '确认上次分支结果',
        ),
      };
      return {
        pending: view.pendingBranch,
        sessionId: view.sessionId,
        draft: view.composer.message,
      };
    }, sessionViewUrl);
    assert.deepEqual(before.pending, pendingB);
    assert.equal(before.sessionId, 'session-b');
    assert.equal(before.draft, 'Draft B unsent');

    response.resolve();
    await waitForRecoveryValue(page, 'ash.branch.session-a', (value) => value === null);
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );

    const after = await page.evaluate(async (url) => {
      const { sessionViews } = await import(url);
      const view = sessionViews.get('session-b');
      const first = window.branchOwnership;
      return {
        sameView: view === first.view,
        samePending: view?.pendingBranch === first.pending,
        pending: view?.pendingBranch,
        draft: view?.composer.message,
        session: view?.sessionId,
        input: document.querySelector('#message-input') === first.input && first.input.isConnected,
        composer: document.querySelector('#composer') === first.composer && first.composer.isConnected,
        conversation:
          document.querySelector('#conversation') === first.conversation && first.conversation.isConnected,
        confirm:
          [...document.querySelectorAll('button')].find(
            (button) => button.textContent === '确认上次分支结果',
          ) === first.confirm && first.confirm.isConnected,
        inputValue: document.querySelector('#message-input')?.value,
        sessionViewsB: sessionViews.get('session-b') === first.view,
        aPending: sessionViews.get('session-a')?.pendingBranch ?? null,
        aDraft: sessionViews.get('session-a')?.composer.message,
      };
    }, sessionViewUrl);
    assert.ok(after.sameView, 'The second session view remains the same object');
    assert.equal(
      after.samePending,
      true,
      'The old response leaves the second pending branch identity intact',
    );
    assert.deepEqual(after.pending, pendingB);
    assert.equal(after.draft, 'Draft B unsent');
    assert.equal(after.session, 'session-b');
    assert.ok(after.input, 'The visible input node is not rebuilt');
    assert.ok(after.composer, 'The composer node is not rebuilt');
    assert.ok(after.conversation, 'The conversation node is not rebuilt');
    assert.ok(after.confirm, 'The pending confirmation control is not rebuilt');
    assert.equal(after.inputValue, 'Draft B unsent');
    assert.ok(after.sessionViewsB);
    assert.equal(after.aPending, null, 'Only the original request view clears its pending branch');
    assert.equal(after.aDraft, 'Draft A unsent', 'The original view keeps its own draft');
    assert.deepEqual(await readRecoveryValue(page, 'ash.branch.session-b'), pendingB);
    assert.deepEqual(await readRecoveryValue(page, `ash.input.${project.id}/session-b`), draftB);
    assert.equal(await readRecoveryValue(page, 'ash.branch.session-a'), null);
    assert.equal(
      (await readRecoveryValue(page, `ash.input.${project.id}/session-a`))?.text,
      'Draft A unsent',
    );
    assert.equal(await page.getByRole('button', { name: '确认上次分支结果', exact: true }).count(), 1);
    assert.equal(calls.filter((method) => method === 'branch/select').length, 1);
    assert.equal(
      calls.filter((method) => method === 'subscription/subscribe').length,
      subscriptions,
      'The late branch response does not resubscribe the second session',
    );
    if (delivery === 'failure')
      assert.equal(
        await page.locator('#notice').isVisible(),
        false,
        'The failed owner is not the visible pane',
      );
    assert.deepEqual(errors, []);

    await page.locator('[data-sidebar-projects] .session-row[data-session="session-a"]').click();
    await page.waitForFunction(() => document.querySelector('#session-title')?.textContent === 'Session A');
    await page.waitForFunction(() => document.querySelector('#message-input')?.value === 'Draft A unsent');
    assert.equal(await page.getByRole('button', { name: '确认上次分支结果', exact: true }).count(), 0);
    console.log(
      `Branch ownership: ${delivery} clears only the original request and preserves the other view`,
    );
  } finally {
    response.resolve();
    await page.close();
  }
}

async function realSession(projectId, title) {
  const id = randomUUID();
  await rpcCall(api, 'session/create', { session_id: id, project_id: projectId });
  let snapshot = await rpcCall(api, 'session/read', { session_id: id });
  let session = snapshot.sessions.find((entry) => entry.id === id);
  await rpcCall(api, 'session/rename', {
    session_id: id,
    title,
    expected_revision: session.revision,
  });
  snapshot = await rpcCall(api, 'session/read', { session_id: id });
  session = snapshot.sessions.find((entry) => entry.id === id);
  return { id, title, branch: session.selected_branch_id, revision: session.revision };
}

async function checkReal(delivery) {
  assert.ok(
    realDirectory?.startsWith('/tmp/'),
    'Real branch ownership runs against an isolated fixture project',
  );
  const realProject = await rpcCall(api, 'project/create', { directory: realDirectory });
  const suffix = randomUUID().slice(0, 8);
  const a = await realSession(realProject.id, `Ownership A ${suffix}`);
  const b = await realSession(realProject.id, `Ownership B ${suffix}`);
  const aBranch = delivery === 'success' ? a.branch : randomUUID();
  const aPending = {
    action: 'select',
    target: aBranch,
    params: {
      session_id: a.id,
      branch_id: aBranch,
      expected_revision: a.revision,
    },
  };
  const bPending = {
    action: 'select',
    target: b.branch,
    params: { session_id: b.id, branch_id: b.branch, expected_revision: b.revision },
  };
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(
    ({ projectId, a, b, aPending, bPending }) => {
      localStorage.setItem('ash.last-session', JSON.stringify({ project: projectId, id: a.id }));
      localStorage.setItem(
        `ash.input.${projectId}/${a.id}`,
        JSON.stringify({ text: 'Real draft A', attachments: [] }),
      );
      localStorage.setItem(
        `ash.input.${projectId}/${b.id}`,
        JSON.stringify({ text: 'Real draft B', attachments: [] }),
      );
      localStorage.setItem(`ash.branch.${a.id}`, JSON.stringify(aPending));
      localStorage.setItem(`ash.branch.${b.id}`, JSON.stringify(bPending));
    },
    { projectId: realProject.id, a, b, aPending, bPending },
  );
  const started = Promise.withResolvers();
  const held = [];
  let branchRequests = 0;
  let branchRequestId;
  let releaseResponse = () => {};
  await page.routeWebSocket('**/rpc', (route) => {
    const server = route.connectToServer();
    route.onMessage((raw) => {
      const packet = JSON.parse(String(raw));
      for (const request of Array.isArray(packet) ? packet : [packet])
        if (request.method === 'branch/select') {
          branchRequests++;
          branchRequestId = request.id;
          started.resolve(request.params);
        }
      server.send(raw);
    });
    server.onMessage((raw) => {
      const packet = JSON.parse(String(raw));
      for (const response of Array.isArray(packet) ? packet : [packet]) {
        if (response.id !== undefined && response.id === branchRequestId) {
          held.push(response);
          continue;
        }
        route.send(JSON.stringify(response));
      }
    });
    releaseResponse = () => {
      for (const response of held.splice(0)) route.send(JSON.stringify(response));
    };
  });
  try {
    await page.goto(base);
    await waitForApp(page);
    const confirm = page.getByRole('button', { name: '确认上次分支结果', exact: true });
    await confirm.waitFor();
    await page.waitForFunction(() => document.querySelector('#message-input')?.value === 'Real draft A');
    await confirm.click();
    assert.deepEqual(await started.promise, {
      session_id: a.id,
      branch_id: aPending.target,
      expected_revision: a.revision,
    });
    await page.locator(`[data-sidebar-projects] .session-row[data-session="${b.id}"]`).click();
    await page.waitForFunction(
      (title) => document.querySelector('#session-title')?.textContent === title,
      b.title,
    );
    await page.waitForFunction(() => document.querySelector('#message-input')?.value === 'Real draft B');
    await page.locator('#message-input').fill('Real draft B');
    await waitForRecoveryValue(
      page,
      `ash.input.${realProject.id}/${b.id}`,
      (value) => value?.text === 'Real draft B',
    );
    await confirm.waitFor();
    const sessionViewUrl = await page.evaluate(
      () =>
        performance
          .getEntriesByType('resource')
          .map((entry) => entry.name)
          .find((name) => new URL(name).pathname === '/src/session-view.ts') ?? '/src/session-view.ts',
    );
    const pendingB = await readRecoveryValue(page, `ash.branch.${b.id}`);
    assert.deepEqual(pendingB, bPending);
    const draftB = await readRecoveryValue(page, `ash.input.${realProject.id}/${b.id}`);
    const backendBefore = await rpcCall(api, 'session/read', { session_id: b.id });
    const sessionBefore = backendBefore.sessions.find((entry) => entry.id === b.id);
    const backendBeforeA = await rpcCall(api, 'session/read', { session_id: a.id });
    const sessionBeforeA = backendBeforeA.sessions.find((entry) => entry.id === a.id);
    const before = await page.evaluate(
      async ({ id, url }) => {
        const { sessionViews } = await import(url);
        const view = sessionViews.get(id);
        window.branchOwnership = {
          view,
          pending: view.pendingBranch,
          input: document.querySelector('#message-input'),
          composer: document.querySelector('#composer'),
          conversation: document.querySelector('#conversation'),
          confirm: [...document.querySelectorAll('button')].find(
            (button) => button.textContent === '确认上次分支结果',
          ),
        };
        return { pending: view.pendingBranch, draft: view.composer.message };
      },
      { id: b.id, url: sessionViewUrl },
    );
    assert.deepEqual(before.pending, bPending);
    assert.equal(before.draft, 'Real draft B');

    releaseResponse();
    await waitForRecoveryValue(page, `ash.branch.${a.id}`, (value) => value === null);
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    const after = await page.evaluate(
      async ({ id, url }) => {
        const { sessionViews } = await import(url);
        const view = sessionViews.get(id);
        const first = window.branchOwnership;
        return {
          sameView: view === first.view,
          samePending: view?.pendingBranch === first.pending,
          pending: view?.pendingBranch,
          draft: view?.composer.message,
          input: document.querySelector('#message-input') === first.input && first.input.isConnected,
          composer: document.querySelector('#composer') === first.composer && first.composer.isConnected,
          conversation:
            document.querySelector('#conversation') === first.conversation && first.conversation.isConnected,
          confirm:
            [...document.querySelectorAll('button')].find(
              (button) => button.textContent === '确认上次分支结果',
            ) === first.confirm && first.confirm.isConnected,
          inputValue: document.querySelector('#message-input')?.value,
        };
      },
      { id: b.id, url: sessionViewUrl },
    );
    assert.ok(after.sameView);
    assert.equal(after.samePending, true);
    assert.deepEqual(after.pending, bPending);
    assert.equal(after.draft, 'Real draft B');
    assert.ok(after.input && after.composer && after.conversation && after.confirm);
    assert.equal(after.inputValue, 'Real draft B');
    assert.deepEqual(await readRecoveryValue(page, `ash.branch.${b.id}`), pendingB);
    assert.deepEqual(await readRecoveryValue(page, `ash.input.${realProject.id}/${b.id}`), draftB);
    assert.equal(await readRecoveryValue(page, `ash.branch.${a.id}`), null);
    assert.equal(
      (await readRecoveryValue(page, `ash.input.${realProject.id}/${a.id}`))?.text,
      'Real draft A',
    );
    assert.equal(await page.getByRole('button', { name: '确认上次分支结果', exact: true }).count(), 1);
    assert.equal(branchRequests, 1, 'Only the confirmed original request reaches the real backend');
    assert.equal(
      await page.locator('#notice').isVisible(),
      false,
      'The failed owner is not the visible pane',
    );
    const backendAfter = await rpcCall(api, 'session/read', { session_id: b.id });
    const sessionAfter = backendAfter.sessions.find((entry) => entry.id === b.id);
    assert.equal(sessionAfter.selected_branch_id, sessionBefore.selected_branch_id);
    assert.equal(sessionAfter.revision, sessionBefore.revision);
    const backendAfterA = await rpcCall(api, 'session/read', { session_id: a.id });
    const sessionAfterA = backendAfterA.sessions.find((entry) => entry.id === a.id);
    assert.equal(sessionAfterA.selected_branch_id, sessionBeforeA.selected_branch_id);
    assert.equal(sessionAfterA.revision, sessionBeforeA.revision);
    assert.deepEqual(errors, []);
    console.log(
      `Branch ownership real backend: ${delivery} clears only ${a.id} and leaves ${b.id} pending/draft intact`,
    );
  } finally {
    releaseResponse();
    await page.close();
  }
}

try {
  if (process.env.ASH_BRANCH_OWNERSHIP_REAL === '1')
    for (const delivery of ['success', 'failure']) await checkReal(delivery);
  else for (const delivery of ['success', 'failure']) await check(delivery);
} finally {
  await browser.close();
}
