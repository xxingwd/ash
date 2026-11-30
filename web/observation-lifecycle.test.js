// Real-server packets are delayed, never fabricated. Only this test's Sessions are mutated.
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { EventEmitter, once } from 'node:events';
import { rpcCall, waitForApp } from './test-helpers.js';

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
    snapshots: [],
    holdSession: null,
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
    state.flush = () => {
      for (const packet of state.held.splice(0)) route.send(JSON.stringify(packet));
    };
    route.onMessage((raw) => {
      const parsed = JSON.parse(String(raw));
      for (const call of Array.isArray(parsed) ? parsed : [parsed]) {
        state.calls.push(call);
        if (call.method === 'subscription/subscribe') subscriptions.set(call.id, call.params.scope);
      }
      server.send(raw);
      events.emit('packet');
    });
    server.onMessage((raw) => {
      const parsed = JSON.parse(String(raw));
      for (const packet of Array.isArray(parsed) ? parsed : [parsed]) {
        state.replies.push(packet);
        if (packet.method === 'snapshot') state.snapshots.push(packet.params);
        const scope = subscriptions.get(packet.id) ?? packet.params?.snapshot?.scope;
        if (state.holdSession && scope?.kind === 'session' && scope.session_id === state.holdSession)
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
const view = (snapshot, id) => snapshot.sessions.find((session) => session.id === id);
const read = (id) => rpcCall(base, 'session/read', { session_id: id });
function facts(snapshot) {
  // Read ranges are fresh host observation resources, not persisted Agent facts.
  const { queue_range_id: _queueRange, history, ...rest } = snapshot;
  if (!history) return { ...rest, history };
  const { range_id: _historyRange, ...path } = history;
  return { ...rest, history: path };
}
async function create(project, text) {
  const id = crypto.randomUUID();
  owned.push(id);
  await rpcCall(base, 'session/create', { session_id: id, project_id: project });
  const branch = view(await read(id), id).selected_branch_id;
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
    branch_id: view(await read(id), id).selected_branch_id,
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

try {
  const projects = await rpcCall(base, 'project/list');
  const project = projects[0].id;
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
  await firstWire.wait(
    () =>
      firstWire.held.some((packet) => packet.result?.subscription_id) &&
      firstWire.held.some((packet) => packet.method === 'snapshot'),
  );
  const lateId = firstWire.held.find((packet) => packet.result?.subscription_id).result.subscription_id;
  assert.equal(await first.locator(`.conversation-pane[data-session="${b}"]`).count(), 1);
  await first.locator(`.session-row[data-session="${a}"]`).first().click();
  await first.locator(`.conversation-pane[data-session="${b}"]`).waitFor({ state: 'detached' });
  await first.locator(`.conversation-pane[data-session="${a}"][data-ready="true"]`).waitFor();
  await protect(first, 'draft retained while late B packets arrive');
  const beforeLate = firstWire.calls.length;
  firstWire.holdSession = null;
  firstWire.flush();
  await firstWire.wait(() =>
    firstWire.calls.some(
      (call) => call.method === 'subscription/unsubscribe' && call.params.subscription_id === lateId,
    ),
  );
  const unsubscribe = firstWire.calls.find(
    (call) => call.method === 'subscription/unsubscribe' && call.params.subscription_id === lateId,
  );
  await firstWire.wait(() =>
    firstWire.replies.some((packet) => packet.id === unsubscribe.id && packet.result === null),
  );
  await intact(first, 'draft retained while late B packets arrive');
  const reconnectAt = firstWire.calls.length,
    snapshotAt = firstWire.snapshots.length;
  firstWire.offline = true;
  await visibility(first, true);
  await firstWire.disconnect();
  await first.waitForFunction(() => document.querySelector('#composer button[type=submit]')?.disabled);
  firstWire.offline = false;
  await visibility(first, false);
  await firstWire.wait(() =>
    firstWire.snapshots
      .slice(snapshotAt)
      .some((packet) => packet.snapshot.scope.kind === 'session' && packet.snapshot.scope.session_id === a),
  );
  // Composer writable uses viewReady -> subscriptions.isReady, which is set
  // only after RpcClient.subscribe has installed the initial snapshot.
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
    'Late real subscribe response/snapshot after B disposal is ignored and unsubscribed; reconnect restores A only',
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
  const stopped = await read(a),
    stoppedView = view(stopped, a);
  assert.equal(stoppedView.active_turn_id, null);
  assert.equal(stoppedView.dispatch_enabled, false);
  assert.equal(stoppedView.queued, 1);
  const pending = stopped.turns.filter((turn) => turn.state.kind === 'pending');
  assert.deepEqual(
    pending.map((turn) => turn.state.first_item),
    [retained],
  );
  assert.ok(stopped.items.some((item) => item.id === retained && item.turn_id === pending[0].id));
  const firstQueue = first.locator('[data-pending-entry]');
  assert.equal(await firstQueue.count(), 0, 'Offline A releases the unverified queue range');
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
  const confirmedBeforeClose = await read(a);
  assert.deepEqual(
    facts(confirmedBeforeClose),
    facts(stopped),
    'recovery changes observation only, not confirmed execution/queue facts',
  );
  assert.deepEqual(await rpcCall(base, 'goal/read', { session_id: a }), goal);
  assert.equal(await rpcCall(base, 'goal/continuation', { session_id: a }), null);
  await second.context().close();
  assert.deepEqual(
    facts(await read(a)),
    facts(confirmedBeforeClose),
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
