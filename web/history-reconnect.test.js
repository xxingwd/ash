// Real Solid transcript and socket lifecycle, with a controllable v15 server fixture.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { makeSession, waitForApp } from './test-helpers.js';

const failBridge = process.env.ASH_WEB_TEST_PHASE === 'bridge-error';
const project = { id: 'project', name: 'Test', directory: '/fixture', archived: false };
const session = makeSession('session', project.id, { active_turn_id: null });
const branch = session.selected_branch_id;
const end = (turn_id) => ({ kind: 'end_of_turn', turn_id });
const rows = Array.from({ length: 7 }, (_, i) => ({
  id: `turn-${i}`,
  branch_id: branch,
  session_id: session.id,
  created_at: session.created_at,
  state: {
    kind: 'finished',
    execution: 'conversation',
    parent: i ? end(`turn-${i - 1}`) : null,
    result: { kind: 'yielded' },
    started_at: session.created_at,
    finished_at: session.created_at,
    usage: session.usage,
    consumed_through: null,
  },
  has_output: true,
}));
const history = (id, start, stop, before = null, after = null) => {
  const turns = rows.slice(start, stop);
  return {
    range: {
      range_id: id,
      branch_id: branch,
      turn_ids: turns.map((turn) => turn.id),
      visible_ends: turns.map((turn) => end(turn.id)),
      visible_cursor: end(rows[stop - 1].id),
      messages_complete: true,
      before,
      after,
    },
    turns,
    items: turns.map((turn) => ({
      id: `reply-${turn.id}`,
      turn_id: turn.id,
      position: 1,
      durability: 'confirmed',
      body: {
        kind: 'message',
        source: { kind: 'assistant' },
        submission: null,
        reply_to: null,
        has_detail: false,
        content: [{ kind: 'text', text: `Body of ${turn.id}`, truncated: false }],
      },
    })),
  };
};
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await browser.newPage({ viewport: { width: 1024, height: 768 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const sockets = [];
  const releases = [];
  const writes = [];
  let deliverBridge;
  await page.routeWebSocket('**/rpc', (socket) => {
    sockets.push(socket);
    const reconnect = sockets.length > 1;
    const initial = reconnect ? history('new-tail', 6, 7, 'turn-6') : history('old-tail', 0, 2);
    const send = (value) => socket.send(JSON.stringify({ jsonrpc: '2.0', ...value }));
    let serial = 0;
    socket.onMessage((raw) => {
      const { id, method, params } = JSON.parse(String(raw));
      switch (method) {
        case 'initialize':
          send({ id, result: { protocol_version: 15, instance_id: 'same-runtime' } });
          break;
        case 'subscription/subscribe': {
          const scope = params.scope;
          const subscription_id = String(++serial);
          const reading = scope.kind === 'session';
          const snapshot = {
            scope,
            projects: [project],
            sessions: scope.kind === 'projects' ? [] : [session],
            branches: reading
              ? [
                  {
                    id: branch,
                    session_id: session.id,
                    fork: null,
                    head: { kind: 'fixed', cursor: initial.range.visible_cursor },
                  },
                ]
              : [],
            turns: reading ? initial.turns : [],
            items: reading ? initial.items : [],
            history: reading ? initial.range : null,
            queue_range_id: null,
            queue_next: null,
            communications: { entries: [], before: null },
          };
          send({ id, result: { subscription_id } });
          send({ method: 'snapshot', params: { subscription_id, snapshot } });
          break;
        }
        case 'session/history': {
          assert.ok(reconnect);
          assert.deepEqual(params.position, { kind: 'before', turn_id: 'turn-6' });
          const { subscription_id, request_id } = params;
          send({ id, result: null });
          deliverBridge = () =>
            send({
              method: 'page',
              params: {
                subscription_id,
                request_id,
                page: failBridge
                  ? {
                      kind: 'error',
                      error: { kind: 'Conflict', message: 'Fixture bridge failed', item_id: null },
                    }
                  : { kind: 'history', page: history('new-bridge', 0, 6, null, 'turn-5') },
              },
            });
          break;
        }
        case 'subscription/releaseRange':
          releases.push(params.range_id);
          send({ id, result: null });
          break;
        case 'terminal/list':
          send({ id, result: [] });
          break;
        case 'model/list':
          send({ id, result: { current: 'fixture/coding', choices: [] } });
          break;
        default:
          if (method.startsWith('session/') && method !== 'session/read') writes.push(method);
          send({ id, result: null });
      }
    });
  });
  await page.goto(`${server.resolvedUrls.local[0]}sessions/${session.id}`);
  await waitForApp(page);
  const first = page.getByText('Body of turn-0', { exact: true });
  await first.waitFor();
  const node = await first.elementHandle();
  const offset = await first.evaluate((element) => {
    const text = element.firstChild;
    getSelection().setBaseAndExtent(text, 0, text, 4);
    return (
      element.getBoundingClientRect().top - element.closest('.scroll-viewport').getBoundingClientRect().top
    );
  });
  const stillReading = () =>
    node.evaluate(
      (element) =>
        element.isConnected &&
        getSelection().anchorNode === element.firstChild &&
        getSelection().focusNode === element.firstChild &&
        getSelection().anchorOffset === 0 &&
        getSelection().focusOffset === 4 &&
        getSelection().toString() === 'Body',
    );
  await sockets[0].close({ code: 1012, reason: 'exercise reconnect history' });
  const deadline = Date.now() + 5000;
  while (!deliverBridge && Date.now() < deadline) {
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
  }
  assert.ok(deliverBridge, 'new observation reads the gap back to the old history');
  assert.equal(await stillReading(), true, 'old reader stays mounted and selected before the bridge');
  assert.equal(await page.getByText('Body of turn-6', { exact: true }).count(), 0, 'no discontinuous tail');
  deliverBridge();
  await page.getByText('Body of turn-6', { exact: true }).waitFor();
  if (failBridge) {
    await page.getByText('Fixture bridge failed', { exact: true }).waitFor();
    assert.equal(
      await node.evaluate((element) => element.isConnected),
      false,
      'unproven old history is removed',
    );
    assert.equal(await page.locator('[data-turn]').count(), 1);
  } else {
    assert.equal(await stillReading(), true, 'replacement keeps the selected node mounted');
    const newOffset = await node.evaluate(
      (element) =>
        element.getBoundingClientRect().top - element.closest('.scroll-viewport').getBoundingClientRect().top,
    );
    assert.ok(
      Math.abs(newOffset - offset) <= 2,
      `original reading position stays within 2px: ${offset} → ${newOffset}`,
    );
    assert.equal(await page.locator('[data-turn]').count(), 7);
  }
  assert.deepEqual(writes, [], 'history reconnect does not replay writes');
  assert.ok(!releases.includes('old-tail'), 'old leases are not sent to the new observation');
  assert.deepEqual(errors, []);
  console.log(
    failBridge
      ? 'failed gap read kept old history until failure, then showed only verified history'
      : 'same-instance history reconnect preserved node, selection and position across a delayed gap read',
  );
} finally {
  await browser?.close();
  await server.close();
}
