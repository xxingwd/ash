import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  conversationTurn,
  makeTurnSession,
  messageItem,
  mockTurnRpc,
  readRecoveryValue,
  turnFixture,
  waitForApp,
} from './test-helpers.js';
import {
  notifyChange,
  fixtureMetadata,
  setFixtureBranch,
  anchorHistory,
  seedFixture,
} from './test-fixtures/rpc.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

async function checkEdit(delivery) {
  const failed = delivery === 'failure' || delivery === 'unknown';
  const delayedHistory = delivery === 'delayed-history' || delivery === 'directory-first';
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [],
    calls = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const project = { id: 'project', directory: '/fixture/branch', name: 'Branch fixture', archived: false };
  let session = makeTurnSession('session', project.id);
  const end = (turn) => ({ kind: 'end_of_turn', turn_id: turn.id });
  const prefix = conversationTurn('prefix', { sessionId: session.id });
  const reply = conversationTurn('reply', { sessionId: session.id, parent: end(prefix) });
  const prefixItem = messageItem(
    prefix.id,
    'prefix-text',
    0,
    Array.from({ length: 90 }, (_, i) => `Stable paragraph ${i}`).join('\n\n'),
  );
  const input = messageItem(reply.id, 'edited-input', 0, 'Edit this input', {
    source: { kind: 'user' },
    submission: {
      original_branch_id: reply.branch_id,
      original_mode: 'followup',
      queue_order: '1',
      created_at: reply.created_at,
    },
  });
  const output = messageItem(reply.id, 'reply-text', 1, 'Reply to remove');
  const branchAt = (id, turn, fork = null) => ({
    id,
    session_id: session.id,
    fork,
    head: { kind: 'fixed', cursor: end(turn) },
  });
  let turns = [prefix, reply],
    items = [prefixItem, input, output],
    branches = [branchAt(reply.branch_id, reply)],
    editSnapshot,
    deleted = false;
  const snapshot = (scope) => {
    const value = turnFixture(scope, [project], deleted ? [] : [session]);
    if (scope.kind === 'session' && !deleted) {
      value.branches = branches;
      value.history = {
        range: {
          branch_id: session.selected_branch_id,
          visible_cursor: end(turns.at(-1)),
          visible_ends: turns.map(end),
          turn_ids: turns.map(({ id }) => id),
          messages_complete: true,
          before: null,
          after: null,
        },
        turns: turns,
        items: items,
      };
    }
    return value;
  };
  const started = Promise.withResolvers(),
    response = Promise.withResolvers(),
    historyStarted = Promise.withResolvers(),
    historyResponse = Promise.withResolvers();
  let requestedBranch, registrySubscription, projectSubscription, subscription, socket;
  await page.addInitScript(() => {
    localStorage.setItem('ash.last-session', JSON.stringify({ id: 'session' }));
    const animate = Element.prototype.animate;
    window.draftReturns = 0;
    Element.prototype.animate = function (keyframes, options) {
      if (options?.id === 'draft-return') window.draftReturns++;
      return animate.call(this, keyframes, options);
    };
  });
  await mockTurnRpc(
    page,
    async (call, connection, rpcState) => {
      calls.push(call.method);
      switch (call.method) {
        case 'model/list':
          return { current: 'fixture/coding', choices: [] };
        case 'subscription/unsubscribe':
          return null;
        case 'subscription/subscribe': {
          const id = JSON.stringify(call.params.scope);
          if (call.params.scope.kind === 'projects') registrySubscription = id;
          if (call.params.scope.kind === 'project') projectSubscription = id;
          if (call.params.scope.kind === 'session') {
            subscription = id;
            socket = connection;
          }
          rpcState.seed(snapshot(call.params.scope));
          return null;
        }
        case 'session/history': {
          if (delayedHistory && call.params.branch_id === requestedBranch) {
            historyStarted.resolve();
            await historyResponse.promise;
          }
          const page = snapshot({ kind: 'session', session_id: session.id }).history;
          if (call.params.position.kind === 'anchor') {
            assert.equal(call.params.limit, 1);
            return anchorHistory(page, call.params.position.turn_id);
          }
          return page;
        }
        case 'session/edit': {
          assert.equal(call.params.item_id, input.id);
          assert.equal(call.params.expected_revision, '1');
          requestedBranch = call.params.branch_id;
          started.resolve();
          await response.promise;
          if (failed)
            throw Object.assign(new Error('Edit rejected'), {
              kind: delivery === 'unknown' ? 'OutcomeUnknown' : 'Conflict',
            });
          if (delivery === 'deleted')
            setTimeout(() => {
              fixtureMetadata(connection).projects.set(project.id, {
                ...project,
                name: 'Edit reply delivered',
              });
              notifyChange(connection, registrySubscription, {
                kind: 'project_changed',
                project_id: project.id,
              });
            }, 0);
          const value = editSnapshot ?? snapshot({ kind: 'session', session_id: session.id });
          return {
            session: value.sessions.find((view) => view.id === session.id),
            branches: value.branches,
            draft: { content: [{ kind: 'text', text: 'Edit this input' }] },
          };
        }
        default:
          throw new Error(`Unexpected branch RPC: ${call.method}`);
      }
    },
    { history: true },
  );
  const push = () => {
    seedFixture(socket, snapshot({ kind: 'session', session_id: session.id }));
    notifyChange(socket, subscription, { kind: 'session_changed', session_id: session.id });
    notifyChange(socket, subscription, { kind: 'branches_changed', session_id: session.id });
    notifyChange(socket, subscription, { kind: 'history_changed', session_id: session.id });
  };
  try {
    await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
    await waitForApp(page);
    await page.locator('#message-input').fill('Existing draft');
    const button = page
      .locator('[data-turn=reply] .user-step')
      .getByRole('button', { name: '撤回输入', exact: true });
    await page.locator('[data-turn=reply] .user-step').hover();
    await button.click();
    await started.promise;
    if (delivery === 'submit') {
      await page.locator('#message-input').press('Enter');
      await frames(page);
      assert.equal(
        calls.filter((method) => method === 'session/send').length,
        0,
        'Enter cannot send to the old branch while editing is pending',
      );
      assert.ok(await page.getByRole('button', { name: '发送消息', exact: true }).isDisabled());
      assert.ok(await page.locator('.model-trigger').isDisabled());
      assert.equal(await page.locator('#message-input').inputValue(), 'Existing draft');
      await page.locator('#composer input[type="file"]').setInputFiles({
        name: 'note.txt',
        mimeType: 'text/plain',
        buffer: Buffer.from('Draft attachment'),
      });
      await page.locator('.composer-file').waitFor();
    }
    if (delivery === 'deleted') {
      editSnapshot = snapshot({ kind: 'session', session_id: session.id });
      deleted = true;
      fixtureMetadata(socket).sessions.delete(session.id);
      notifyChange(socket, subscription, { kind: 'session_deleted', session_id: session.id });
      await page.locator(`.session-row[data-session="${session.id}"]`).first().waitFor({ state: 'detached' });
      response.resolve();
      // The marker follows the reply on the same socket, so its render acknowledges reply handling.
      await page.getByText('Edit reply delivered', { exact: true }).first().waitFor();
      assert.equal(
        await page.locator(`.session-row[data-session="${session.id}"]`).count(),
        0,
        'A late edit response cannot resurrect a deleted session',
      );
      assert.equal(
        await readRecoveryValue(page, 'ash.input.project/session'),
        null,
        'A late edit response cannot recreate a deleted draft',
      );
      assert.deepEqual(errors, []);
      console.log('Branch edit: deletion before reply does not resurrect session or draft');
      return;
    }
    await page.locator('#conversation').evaluate((host) => {
      host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -1 }));
      host.scrollTop = 200;
    });
    await frames(page);
    assert.equal(
      await page.locator('#scroll-bottom').isVisible(),
      true,
      'The edit starts with tail following paused',
    );
    await page.evaluate(() => {
      const prefix = document.querySelector('[data-turn=prefix]');
      const host = document.getElementById('conversation');
      const nodes = [prefix, ...prefix.querySelectorAll('.conversation-step,.markdown,p')];
      const anchor = [...prefix.querySelectorAll('p')].find(
        (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
      );
      const removed = [];
      const observer = new MutationObserver((records) => {
        for (const record of records)
          for (const node of record.removedNodes)
            if (nodes.some((original) => node === original || node.contains(original))) removed.push(node);
      });
      observer.observe(document.getElementById('conversation'), { subtree: true, childList: true });
      window.editView = {
        nodes,
        removed,
        observer,
        top: host.scrollTop,
        anchor,
        anchorTop: anchor.getBoundingClientRect().top,
      };
    });
    const subscriptions = calls.filter((method) => method === 'subscription/subscribe').length;
    if (!failed) {
      const branch = branchAt(requestedBranch, prefix, end(prefix));
      branches = [...branches, branch];
      session = { ...session, revision: '2', selected_branch_id: branch.id };
      turns = [prefix];
      items = [prefixItem];
      editSnapshot = snapshot({ kind: 'session', session_id: session.id });
    }
    if (delivery === 'newer-snapshot' || delivery === 'newer-branch') {
      if (delivery === 'newer-branch') {
        push();
        await page.locator('[data-turn=reply]').waitFor({ state: 'detached' });
      }
      const branchId = delivery === 'newer-snapshot' ? 'other-client-branch' : session.selected_branch_id;
      const newer = {
        ...conversationTurn('newer-output', { sessionId: session.id, parent: end(prefix) }),
        branch_id: branchId,
      };
      const newerItem = messageItem(newer.id, 'newer-text', 0, 'A newer reply');
      const branch = branchAt(branchId, newer, end(prefix));
      turns = [prefix, newer];
      items = [prefixItem, newerItem];
      branches = [...branches.filter(({ id }) => id !== branchId), branch];
      if (delivery === 'newer-snapshot') {
        session = { ...session, revision: '3', title: 'Newer version', selected_branch_id: branchId };
        push();
      } else {
        setFixtureBranch(fixtureMetadata(socket), branch);
        for (const event of [
          { kind: 'history_changed', session_id: session.id },
          { kind: 'turn_changed', session_id: newer.session_id, turn_id: newer.id },
          { kind: 'branches_changed', session_id: branch.session_id },
        ])
          notifyChange(socket, subscription, event);
      }
      await page.getByText('A newer reply', { exact: true }).waitFor();
    }
    if (delayedHistory) {
      if (delivery === 'directory-first') {
        assert.ok(projectSubscription);
        seedFixture(socket, snapshot({ kind: 'session', session_id: session.id }));
        notifyChange(socket, projectSubscription, { kind: 'session_changed', session_id: session.id });
      } else push();
      await historyStarted.promise;
      await page.locator('[data-turn=reply]').waitFor({ state: 'detached' });
      await frames(page);
      assert.ok(
        await page.locator('[data-turn=prefix]').isVisible(),
        'The shared prefix remains visible while replacement history is pending',
      );
      assert.equal(
        await page.locator('[data-turn=reply]').count(),
        0,
        'Withdrawn content is not retained as part of the shared prefix',
      );
      if (delivery === 'directory-first') push();
      historyResponse.resolve();
    }
    if (delivery === 'push-first') {
      push();
      await page.locator('[data-turn=reply] .user-step').waitFor({ state: 'detached' });
      await frames(page);
      assert.equal(
        await page.getByRole('button', { name: '确认上次分支结果', exact: true }).count(),
        0,
        'An operation still awaiting its response does not show recovery UI',
      );
      assert.equal(await page.locator('textarea#message-input').inputValue(), 'Existing draft');
    }
    response.resolve();
    if (failed) {
      await page.getByText('Edit rejected', { exact: true }).waitFor();
      assert.equal(await page.locator('[data-turn=reply] .user-step').count(), 1);
      assert.equal(await page.locator('textarea#message-input').inputValue(), 'Existing draft');
    } else {
      await page.waitForFunction(
        () => document.querySelector('textarea#message-input').value === 'Edit this input\n\nExisting draft',
      );
      if (delivery === 'response-first') push();
      await page.locator('[data-turn=reply]').waitFor({ state: 'detached' });
      await page.waitForFunction(
        () => document.activeElement === document.querySelector('textarea#message-input'),
      );
      if (delivery === 'newer-snapshot' || delivery === 'newer-branch') {
        assert.equal(
          await page.getByText('A newer reply', { exact: true }).count(),
          1,
          'A late reply cannot roll back a newer observed history',
        );
        if (delivery === 'newer-snapshot')
          assert.equal(await page.locator('#session-title').textContent(), 'Newer version');
      }
    }
    await frames(page);
    assert.equal(
      await page.evaluate(() => window.draftReturns),
      failed ? 0 : 1,
      'Only a successful draft restoration animates the composer',
    );
    const continuity = await page.evaluate(() => {
      const { nodes, removed, observer, top, anchor, anchorTop } = window.editView;
      observer.disconnect();
      return {
        connected: nodes.every((node) => node.isConnected),
        removed: removed.length,
        top,
        current: document.getElementById('conversation').scrollTop,
        anchorDelta: anchor.getBoundingClientRect().top - anchorTop,
      };
    });
    assert.ok(
      continuity.connected && continuity.removed === 0,
      `Prefix DOM remains mounted: ${JSON.stringify(continuity)}`,
    );
    assert.ok(
      Math.abs(continuity.current - continuity.top) <= 1 || (failed && Math.abs(continuity.anchorDelta) <= 1),
      `Editing preserves paused reading: ${JSON.stringify(continuity)}`,
    );
    assert.equal(
      await page.getByRole('button', { name: '确认上次分支结果', exact: true }).count(),
      delivery === 'unknown' ? 1 : 0,
      'Recovery UI only appears when the completed request has an unknown outcome',
    );
    assert.equal(calls.filter((method) => method === 'session/edit').length, 1);
    assert.equal(
      calls.filter((method) => method === 'session/send').length,
      0,
      'Editing only restores a draft',
    );
    assert.equal(calls.filter((method) => method === 'subscription/subscribe').length, subscriptions);
    assert.deepEqual(errors, []);
    console.log(`Branch edit: ${delivery} preserves prefix DOM, reading position and draft ownership`);
  } finally {
    response.resolve();
    historyResponse.resolve();
    await page.close();
  }
}

try {
  for (const delivery of [
    'deleted',
    'submit',
    'newer-snapshot',
    'newer-branch',
    'response-only',
    'delayed-history',
    'directory-first',
    'push-first',
    'response-first',
    'failure',
    'unknown',
  ])
    await checkEdit(delivery);
} finally {
  await browser.close();
}
