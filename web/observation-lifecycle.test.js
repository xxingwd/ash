// Real-server packets are delayed, never fabricated. Only this test's Sessions are mutated.
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { EventEmitter, once } from 'node:events';
import { rpcCall, readSessionHistory, waitForApp, waitForRecoveryValue } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5299';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const owned = [],
  errors = [];
const contexts = [];
async function page() {
  const context = await browser.newContext({ viewport: { width: 1440, height: 800 }, colorScheme: 'light' });
  contexts.push(context);
  const current = await context.newPage();
  current.on('pageerror', (error) => errors.push(error.message));
  return current;
}
async function wire(page) {
  const events = new EventEmitter();
  const state = {
    calls: [],
    replies: [],
    held: [],
    holdSession: null,
    holdHistory: null,
    offline: false,
    disconnect: null,
    flush: null,
  };
  state.wait = async (predicate) => {
    while (!predicate()) await once(events, 'packet', { signal: AbortSignal.timeout(15000) });
  };
  await page.routeWebSocket('**/rpc', (route) => {
    if (state.offline) {
      void route.close();
      return;
    }
    const server = route.connectToServer();
    state.disconnect = async () => {
      await route.close();
      await server.close();
    };
    const subscriptions = new Map();
    const historyReads = new Map();
    state.flush = () => {
      for (const packet of state.held.splice(0)) route.send(JSON.stringify(packet));
    };
    route.onMessage((raw) => {
      const parsed = JSON.parse(String(raw));
      for (const call of Array.isArray(parsed) ? parsed : [parsed]) {
        state.calls.push(call);
        if (call.method === 'subscription/subscribe') subscriptions.set(call.id, call.params.scope);
        if (call.method === 'session/history') historyReads.set(call.id, call.params.session_id);
      }
      server.send(raw);
      events.emit('packet');
    });
    server.onMessage((raw) => {
      const parsed = JSON.parse(String(raw));
      for (const packet of Array.isArray(parsed) ? parsed : [parsed]) {
        state.replies.push(packet);
        const scope = subscriptions.get(packet.id) ?? packet.params?.scope;
        if (
          (state.holdSession && scope?.kind === 'session' && scope.session_id === state.holdSession) ||
          (state.holdHistory && historyReads.get(packet.id) === state.holdHistory)
        )
          state.held.push(packet);
        else route.send(JSON.stringify(packet));
      }
      events.emit('packet');
    });
    route.onClose((code, reason) => {
      void server.close({ code, reason });
    });
  });
  return state;
}
const read = (id) => rpcCall(base, 'session/read', { session_id: id });
async function facts(id) {
  const metadata = await read(id);
  const branch_id = metadata.selected_branch_id;
  return {
    metadata,
    history: await readSessionHistory(base, id, branch_id),
    queue: await rpcCall(base, 'session/queue', { session_id: id, branch_id }),
  };
}
async function create(project, text) {
  const id = crypto.randomUUID();
  owned.push(id);
  await rpcCall(base, 'session/create', { session_id: id, project_id: project });
  const branch = (await read(id)).selected_branch_id;
  await rpcCall(base, 'session/send', {
    branch_id: branch,
    input_item_id: crypto.randomUUID(),
    mode: 'followup',
    input: { content: [{ kind: 'text', text }] },
  });
  return id;
}
async function send(id, text) {
  const message = crypto.randomUUID();
  await rpcCall(base, 'session/send', {
    branch_id: (await read(id)).selected_branch_id,
    input_item_id: message,
    mode: 'followup',
    input: { content: [{ kind: 'text', text }] },
  });
  return message;
}
async function visit(page, id) {
  await page.goto(`${base}/sessions/${id}`);
  await waitForApp(page);
  await page.locator(`.conversation-pane[data-session="${id}"][data-ready="true"]`).waitFor();
}
async function protect(page, draft) {
  await page.locator('#message-input').fill(draft);
  await page.waitForFunction(() => {
    const host = document.querySelector('#conversation');
    return host && host.scrollHeight > host.clientHeight + 100;
  });
  await page.locator('#conversation').evaluate((host) => {
    host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -100 }));
    const paragraph = host.querySelector('.conversation-entry .assistant-message .markdown p');
    if (!paragraph) throw new Error('fixture requires confirmed output paragraphs');
    host.scrollTop += paragraph.getBoundingClientRect().top - host.getBoundingClientRect().top + 100;
    host.dispatchEvent(new Event('scroll'));
  });
  await page.waitForFunction(() => document.querySelector('#conversation')?.scrollTop > 0);
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  await page.evaluate(() => {
    const host = document.querySelector('#conversation');
    const node = [...host.querySelectorAll('.conversation-entry .assistant-message .markdown p')].find(
      (item) => {
        const box = item.getBoundingClientRect(),
          bounds = host.getBoundingClientRect();
        return box.top >= bounds.top && box.bottom < bounds.bottom && item.textContent.trim();
      },
    );
    if (!node) throw new Error('fixture requires a visible confirmed paragraph');
    const selection = window.getSelection(),
      range = document.createRange();
    range.selectNodeContents(node);
    selection.removeAllRanges();
    selection.addRange(range);
    const removed = [];
    const observer = new MutationObserver((records) => {
      for (const record of records)
        for (const gone of record.removedNodes) if (gone === node || gone.contains(node)) removed.push(gone);
    });
    observer.observe(host, { childList: true, subtree: true });
    window.lifecycleReading = {
      node,
      host,
      input: document.querySelector('#message-input'),
      top: host.scrollTop,
      y: node.getBoundingClientRect().top,
      text: selection.toString(),
      anchor: selection.anchorNode,
      anchorOffset: selection.anchorOffset,
      focus: selection.focusNode,
      focusOffset: selection.focusOffset,
      removed,
      observer,
    };
  });
}
async function intact(page, draft) {
  assert.equal(await page.locator('#message-input').inputValue(), draft);
  assert.ok(
    await page.evaluate(() => {
      const saved = window.lifecycleReading,
        selection = window.getSelection();
      return (
        saved.node.isConnected &&
        saved.host === document.querySelector('#conversation') &&
        saved.input === document.querySelector('#message-input') &&
        !saved.removed.length &&
        selection.toString() === saved.text &&
        selection.anchorNode === saved.anchor &&
        selection.anchorOffset === saved.anchorOffset &&
        selection.focusNode === saved.focus &&
        selection.focusOffset === saved.focusOffset &&
        Math.abs(saved.host.scrollTop - saved.top) <= 1 &&
        Math.abs(saved.node.getBoundingClientRect().top - saved.y) <= 1
      );
    }),
    'confirmed DOM identity, selection endpoints, reading anchor and draft must survive',
  );
}
const forbidden = (calls) =>
  calls.filter((call) => ['session/send', 'session/resume', 'goal/arm'].includes(call.method));
async function visibility(page, hidden) {
  await page.evaluate((value) => {
    Object.defineProperty(document, 'hidden', { configurable: true, value });
    document.dispatchEvent(new Event('visibilitychange'));
  }, hidden);
}

async function checkSendingAcrossBranchReads(project) {
  const id = crypto.randomUUID();
  owned.push(id);
  await rpcCall(base, 'session/create', { session_id: id, project_id: project });
  const oldBranch = (await read(id)).selected_branch_id;
  const client = await page();
  const traffic = await wire(client);
  await client.addInitScript(() => {
    const original = Object.getOwnPropertyDescriptor(IDBDatabase.prototype, 'transaction').value;
    IDBDatabase.prototype.transaction = function (names, mode, options) {
      const tx = original.call(this, names, mode, options);
      if (this.name !== 'ash-recovery' || mode !== 'readwrite' || !window.holdSendPersistence) return tx;
      window.holdSendPersistence = false;
      const gate = Promise.withResolvers();
      window.releaseSendPersistence = gate.resolve;
      const listen = tx.addEventListener.bind(tx);
      tx.addEventListener = (type, listener, options) => {
        if (type !== 'complete') return listen(type, listener, options);
        listen(
          type,
          (event) => {
            window.sendPersistenceHeld = true;
            void gate.promise.then(() => listener(event));
          },
          options,
        );
      };
      return tx;
    };
  });
  traffic.holdHistory = id;
  await client.goto(`${base}/sessions/${id}`);
  await waitForApp(client);
  await traffic.wait(() => traffic.held.some((packet) => packet.result?.range?.branch_id === oldBranch));
  const input = client.locator('#message-input');
  const sendButton = client.getByRole('button', { name: '发送消息', exact: true });
  const sends = () => traffic.calls.filter((call) => call.method === 'session/send');
  await input.fill('Send while history is held');
  await sendButton.click();
  await traffic.wait(() => sends().some(({ id }) => traffic.replies.some((packet) => packet.id === id)));
  assert.equal(sends().length, 1);
  assert.equal(sends()[0].params.branch_id, oldBranch);
  assert.ok(traffic.replies.some((packet) => packet.id === sends()[0].id && packet.result === null));
  assert.ok(traffic.held.length > 0, 'The history reply is still held after commit ACK');
  traffic.holdHistory = null;
  traffic.flush();
  await client
    .locator('.conversation-entry[aria-busy="false"]')
    .getByText('Fixture reply:', { exact: false })
    .waitFor();
  await client.locator('#composer[data-phase="idle"]').waitFor();

  const nextDraft = 'Keep this draft on a branch change';
  await input.fill(nextDraft);
  await waitForRecoveryValue(client, `ash.input.${project}/${id}`, (value) => value?.text === nextDraft);
  await client.evaluate(() => {
    window.holdSendPersistence = true;
  });
  await sendButton.click();
  await client.waitForFunction(() => window.sendPersistenceHeld === true);
  assert.equal(sends().length, 1, 'A durable send identity has not yet been published to the submitter');

  const branch = crypto.randomUUID();
  await rpcCall(base, 'session/fork', {
    session_id: id,
    branch_id: branch,
    after_cursor: null,
    expected_revision: (await read(id)).revision,
  });
  await traffic.wait(() =>
    traffic.calls.some((call) => call.method === 'session/history' && call.params.branch_id === branch),
  );
  await client.evaluate(() => window.releaseSendPersistence());
  await client.getByText('分支已变化，请确认目标后重试。', { exact: true }).waitFor();
  assert.equal(sends().length, 1, 'Switching branches during persistence must not send the stale request');
  assert.equal(await input.inputValue(), nextDraft);
  await assert.rejects(
    rpcCall(base, 'session/send', {
      branch_id: oldBranch,
      input_item_id: crypto.randomUUID(),
      mode: 'followup',
      input: { content: [{ kind: 'text', text: 'Reject this stale branch' }] },
    }),
    /conflict/i,
  );
  await sendButton.click();
  await traffic.wait(() => sends().length === 2);
  assert.equal(sends()[1].params.branch_id, branch);
  await client
    .locator('.conversation-entry[aria-busy="false"]')
    .getByText('Fixture reply:', { exact: false })
    .waitFor();
  console.log(
    'History does not block a committed send; a branch change during persistence preserves the draft and rejects stale targets',
  );
  await client.context().close();
}

try {
  const projects = await rpcCall(base, 'project/list');
  const project = projects[0].id;
  await checkSendingAcrossBranchReads(project);
  const a = await create(
    project,
    Array.from({ length: 38 }, (_, index) => `Reading anchor ${index}: confirmed evidence.`).join('\n\n'),
  );
  const b = await create(project, 'disposable subscription target');
  const first = await page(),
    firstWire = await wire(first);
  await visit(first, a);
  // The fixture streams this long reading anchor in four-character chunks at 80ms each.
  await first.locator('#composer[data-phase="idle"]').waitFor({ timeout: 90_000 });
  firstWire.holdSession = b;
  await first.locator(`.session-row[data-session="${b}"]`).first().click();
  await firstWire.wait(() => firstWire.held.some((packet) => packet.result === null));
  const lateScope = { kind: 'session', session_id: b };
  const isLateUnsubscribe = (call) =>
    call.method === 'subscription/unsubscribe' &&
    call.params.scope.kind === lateScope.kind &&
    call.params.scope.session_id === b;
  assert.equal(await first.locator(`.conversation-pane[data-session="${b}"]`).count(), 1);
  await first.locator(`.session-row[data-session="${a}"]`).first().click();
  await first.locator(`.conversation-pane[data-session="${b}"]`).waitFor({ state: 'detached' });
  await first.locator(`.conversation-pane[data-session="${a}"][data-ready="true"]`).waitFor();
  await protect(first, 'draft retained while late B packets arrive');
  const beforeLate = firstWire.calls.length;
  firstWire.holdSession = null;
  firstWire.flush();
  await firstWire.wait(() => firstWire.calls.some(isLateUnsubscribe));
  const unsubscribe = firstWire.calls.find(isLateUnsubscribe);
  await firstWire.wait(() =>
    firstWire.replies.some((packet) => packet.id === unsubscribe.id && packet.result === null),
  );
  await intact(first, 'draft retained while late B packets arrive');
  const reconnectAt = firstWire.calls.length;
  firstWire.offline = true;
  await visibility(first, true);
  await firstWire.disconnect();
  await first.waitForFunction(() => document.querySelector('#composer button[type=submit]')?.disabled);
  firstWire.offline = false;
  await visibility(first, false);
  await firstWire.wait(() =>
    firstWire.calls
      .slice(reconnectAt)
      .some((call) => call.method === 'session/history' && call.params.session_id === a),
  );
  await first.waitForFunction(
    () => document.querySelector('#composer button[type=submit]')?.disabled === false,
  );
  await first.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  await intact(first, 'draft retained while late B packets arrive');
  const restored = firstWire.calls
    .slice(reconnectAt)
    .filter((call) => call.method === 'subscription/subscribe' && call.params.scope.kind === 'session');
  assert.deepEqual(
    restored.map((call) => call.params.scope.session_id),
    [a],
    'reconnection restores mounted A only, not disposed B',
  );
  assert.deepEqual(forbidden(firstWire.calls.slice(beforeLate)), []);
  console.log(
    'Late real subscribe ACK after B disposal is ignored and unsubscribed; reconnect restores A only',
  );

  const second = await page(),
    secondWire = await wire(second);
  await visit(second, a);
  await send(a, 'hold');
  await first.locator('#composer[data-phase="running"]').waitFor();
  await second.locator('#composer[data-phase="running"]').waitFor();
  const queued = await send(a, 'withdraw from the other client');
  const retained = await send(a, 'keep this explicit task queued across disconnect');
  await first.locator(`[data-pending-entry="${queued}"]`).waitFor();
  await second.locator(`[data-pending-entry="${queued}"]`).waitFor();
  await first.locator(`[data-pending-entry="${retained}"]`).waitFor();
  await rpcCall(base, 'goal/update', {
    session_id: a,
    expected_revision: '0',
    action: { kind: 'create', content: 'observation alone grants no work' },
  });
  await rpcCall(base, 'goal/update', { session_id: a, expected_revision: '1', action: { kind: 'activate' } });
  const goal = await rpcCall(base, 'goal/read', { session_id: a });
  assert.equal(await rpcCall(base, 'goal/continuation', { session_id: a }), null);
  await protect(first, 'multiclient paused-reading draft');
  const firstAt = firstWire.calls.length,
    secondAt = secondWire.calls.length;
  await visibility(first, true);
  firstWire.offline = true;
  await firstWire.disconnect();
  await first.waitForFunction(() => document.querySelector('#composer button[type=submit]')?.disabled);
  // Actions go through page B's real browser WebSocket, not a fabricated event.
  await second.evaluate(
    async ({ id, input }) => {
      const { rpc } = await import('/src/rpc.ts');
      await rpc.call('session/withdraw', { session_id: id, input_item_id: input });
      await rpc.call('session/stop', { root_id: id });
    },
    { id: a, input: queued },
  );
  await second.locator(`[data-pending-entry="${queued}"]`).waitFor({ state: 'detached' });
  const stopped = await facts(a),
    stoppedView = stopped.metadata;
  assert.equal(stoppedView.active_turn_id, null);
  assert.equal(stoppedView.dispatch_enabled, false);
  assert.equal(stoppedView.queued, 1);
  const pending = stopped.queue.turns;
  assert.deepEqual(
    pending.map((turn) => turn.state.first_item),
    [retained],
  );
  assert.ok(stopped.queue.items.some((item) => item.id === retained && item.turn_id === pending[0].id));
  const firstQueue = first.locator('[data-pending-entry]');
  assert.equal(await firstQueue.count(), 0, 'Offline A clears the unverified queue');
  firstWire.offline = false;
  await visibility(first, false);
  await first.locator(`[data-pending-entry="${retained}"]`).waitFor();
  assert.equal(await first.locator(`[data-pending-entry="${queued}"]`).count(), 0);
  await intact(first, 'multiclient paused-reading draft');
  const recovered = firstWire.calls
    .slice(firstAt)
    .filter((call) => call.method === 'subscription/subscribe' && call.params.scope.kind === 'session');
  assert.deepEqual(
    recovered.map((call) => call.params.scope.session_id),
    [a],
  );
  assert.deepEqual(forbidden(firstWire.calls.slice(firstAt)), []);
  assert.deepEqual(forbidden(secondWire.calls.slice(secondAt)), []);
  const confirmedBeforeClose = await facts(a);
  assert.deepEqual(
    confirmedBeforeClose,
    stopped,
    'recovery changes observation only, not confirmed execution/queue facts',
  );
  assert.deepEqual(await rpcCall(base, 'goal/read', { session_id: a }), goal);
  assert.equal(await rpcCall(base, 'goal/continuation', { session_id: a }), null);
  await second.context().close();
  assert.deepEqual(
    await facts(a),
    confirmedBeforeClose,
    'destroying another client does not cancel, submit, resume or consume work',
  );
  await first.screenshot({ path: '/tmp/ash-observation-lifecycle.png' });
  assert.deepEqual(errors, []);
  console.log(
    'Two independent clients reconcile withdrawal/Stop without losing confirmed DOM, selection, draft or reading anchor; client destruction is passive',
  );
} finally {
  await Promise.all(contexts.map((context) => context.close()));
  for (const id of owned) await rpcCall(base, 'session/stop', { root_id: id });
  await browser.close();
}
