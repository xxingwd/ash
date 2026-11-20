import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  textPart,
  waitForApp,
  readRecoveryValue,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

async function checkEdit(delivery) {
  const failed = delivery === 'failure' || delivery === 'unknown';
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [],
    calls = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const project = { id: 'project', directory: '/fixture/branch', name: 'Branch fixture', archived: false };
  let session = makeSession('session', project.id);
  const prefix = makeMessage('prefix', session.id, [
    textPart('prefix-text', Array.from({ length: 90 }, (_, i) => `Stable paragraph ${i}`).join('\n\n')),
  ]);
  const input = makeMessage('edited-input', session.id, [textPart('input-text', 'Edit this input')], {
    parent_id: prefix.id,
    role: 'user',
    execution: null,
    queue_order: '1',
    queue: { kind: 'consumed', by: { session_id: session.id, message_id: 'reply', part_id: null } },
  });
  const reply = makeMessage('reply', session.id, [textPart('reply-text', 'Reply to remove')], {
    parent_id: input.id,
  });
  let messages = [prefix, input, reply],
    branches = [makeBranch(session.id, reply.id)],
    editSnapshot,
    deleted = false;
  const snapshot = (scope) => ({
    scope,
    projects: scope.kind === 'projects' ? [project] : [],
    sessions: scope.kind === 'projects' || deleted ? [] : [session],
    messages: scope.kind === 'session' ? messages : [],
    branches: scope.kind === 'session' ? branches : [],
  });
  const started = Promise.withResolvers(),
    response = Promise.withResolvers();
  let registration = 0,
    requestedBranch,
    registrySubscription,
    subscription,
    socket;
  await page.addInitScript(() =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: 'project', id: 'session' })),
  );
  await mockRpc(page, async (call, connection) => {
    calls.push(call.method);
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 15, instance_id: 'fixture-instance' };
      case 'model/list':
        return { current: 'fixture/coding', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const id = String(++registration);
        if (call.params.scope.kind === 'projects') registrySubscription = id;
        if (call.params.scope.kind === 'session') {
          subscription = id;
          socket = connection;
        }
        return { subscription_id: id, snapshot: snapshot(call.params.scope) };
      }
      case 'session/edit': {
        requestedBranch = call.params.branch_id;
        started.resolve();
        await response.promise;
        if (failed)
          throw Object.assign(new Error('Edit rejected'), {
            kind: delivery === 'unknown' ? 'OutcomeUnknown' : 'Conflict',
          });
        if (delivery === 'deleted')
          setTimeout(
            () =>
              connection.send(
                JSON.stringify({
                  jsonrpc: '2.0',
                  method: 'event',
                  params: {
                    subscription_id: registrySubscription,
                    event: { kind: 'project', project: { ...project, name: 'Edit reply delivered' } },
                  },
                }),
              ),
            0,
          );
        return {
          snapshot: editSnapshot ?? snapshot({ kind: 'session', session_id: session.id }),
          draft: { content: [{ kind: 'text', text: 'Edit this input' }] },
        };
      }
      default:
        throw new Error(`Unexpected branch RPC: ${call.method}`);
    }
  });
  const push = () =>
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'snapshot',
        params: {
          subscription_id: subscription,
          snapshot: snapshot({ kind: 'session', session_id: session.id }),
        },
      }),
    );
  try {
    await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
    await waitForApp(page);
    await page.locator('#message-input').fill('Existing draft');
    const button = page
      .locator('#message-edited-input')
      .getByRole('button', { name: '撤回输入', exact: true });
    await page.locator('#message-edited-input').hover();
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
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'event',
          params: {
            subscription_id: subscription,
            event: { kind: 'session_deleted', session_id: session.id },
          },
        }),
      );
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
      const prefix = document.getElementById('message-prefix');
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
      const branch = {
        ...makeBranch(session.id, prefix.id),
        id: requestedBranch,
        fork_message_id: prefix.id,
      };
      branches = [...branches, branch];
      session = { ...session, revision: '2', selected_branch_id: branch.id };
      messages = [prefix];
      editSnapshot = snapshot({ kind: 'session', session_id: session.id });
    }
    if (delivery === 'newer-snapshot' || delivery === 'newer-branch') {
      if (delivery === 'newer-branch') {
        push();
        await page.locator('#message-edited-input').waitFor({ state: 'detached' });
      }
      const newer = makeMessage('newer-output', session.id, [textPart('newer-text', 'A newer reply')], {
        parent_id: prefix.id,
        branch_id: session.selected_branch_id,
      });
      messages = [prefix, newer];
      if (delivery === 'newer-snapshot') {
        const branch = { ...makeBranch(session.id, newer.id), id: 'other-client-branch' };
        session = { ...session, revision: '3', title: 'Newer version', selected_branch_id: branch.id };
        branches = [...branches, branch];
        messages = [prefix, { ...newer, branch_id: branch.id }];
        push();
      } else {
        // A claim publishes the message and cursor before the new session revision arrives.
        for (const event of [
          { kind: 'message_baseline', range_id: 'fixture-live', message: newer },
          { kind: 'branch', branch: { ...branches.at(-1), head_message_id: newer.id } },
        ])
          socket.send(
            JSON.stringify({
              jsonrpc: '2.0',
              method: 'event',
              params: { subscription_id: subscription, event },
            }),
          );
      }
      await page.getByText('A newer reply', { exact: true }).waitFor();
    }
    if (delivery === 'push-first') {
      push();
      await page.locator('#message-edited-input').waitFor({ state: 'detached' });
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
      assert.equal(await page.locator('#message-edited-input').count(), 1);
      assert.equal(await page.locator('textarea#message-input').inputValue(), 'Existing draft');
    } else {
      await page.waitForFunction(
        () => document.querySelector('textarea#message-input').value === 'Edit this input\n\nExisting draft',
      );
      if (delivery === 'response-first') push();
      await page.locator('.conversation-entry[data-message="reply"]').waitFor({ state: 'detached' });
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
    'push-first',
    'response-first',
    'failure',
    'unknown',
  ])
    await checkEdit(delivery);
} finally {
  await browser.close();
}
