// Real Solid transcript and socket lifecycle, with a controllable RPC21 server fixture.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { makeTurnSession, waitForApp } from './test-helpers.js';

const failForward = process.env.ASH_WEB_TEST_PHASE === 'forward-error';
const project = { id: 'project', name: 'Test', directory: '/fixture', archived: false };
const session = makeTurnSession('session', project.id, { active_turn_id: null });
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
const history = (_id, start, stop, before = null, after = null) => {
  const turns = rows.slice(start, stop);
  return {
    range: {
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
  const writes = [];
  let deliverAnchor;
  const positions = [];
  let failedForward = false;
  await page.routeWebSocket('**/rpc', (socket) => {
    sockets.push(socket);
    const reconnect = sockets.length > 1;
    const initial = reconnect ? history('new-tail', 6, 7, 'turn-6') : history('old-tail', 0, 2);
    const send = (value) => socket.send(JSON.stringify({ jsonrpc: '2.0', ...value }));
    socket.onMessage((raw) => {
      const { id, method, params } = JSON.parse(String(raw));
      switch (method) {
        case 'initialize':
          send({ id, result: { protocol_version: 21, instance_id: 'same-runtime' } });
          break;
        case 'subscription/subscribe':
        case 'subscription/unsubscribe':
          send({ id, result: null });
          break;
        case 'project/list':
          send({ id, result: [project] });
          break;
        case 'project/read':
          send({ id, result: project });
          break;
        case 'project/sessions':
        case 'session/collaboration':
          send({ id, result: [session] });
          break;
        case 'session/read':
          send({ id, result: session });
          break;
        case 'session/branches':
          send({
            id,
            result: [
              {
                id: branch,
                session_id: session.id,
                fork: null,
                head: { kind: 'fixed', cursor: initial.range.visible_cursor },
              },
            ],
          });
          break;
        case 'session/history': {
          if (params.position.kind === 'latest') {
            send({ id, result: initial });
            break;
          }
          assert.ok(reconnect);
          positions.push(params.position);
          if (params.position.kind === 'anchor') {
            assert.equal(params.position.turn_id, 'turn-1');
            deliverAnchor = () => send({ id, result: history('old-anchor', 0, 2, null, 'turn-1') });
            break;
          }
          assert.deepEqual(params.position, { kind: 'after', turn_id: 'turn-1' });
          if (failForward && !failedForward) {
            failedForward = true;
            send({ id, error: { code: -32000, message: 'Forward page failed', data: { kind: 'Conflict' } } });
          } else send({ id, result: history('next-page', 2, 6, 'turn-2', 'turn-5') });
          break;
        }
        case 'session/queue':
          send({
            id,
            result: {
              branch_id: params.branch_id,
              after: params.after ?? null,
              turns: [],
              items: [],
              next: null,
            },
          });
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
  while (!deliverAnchor && Date.now() < deadline)
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
  assert.ok(deliverAnchor, 'reconnect revalidates the reading anchor');
  assert.equal(await stillReading(), true, 'cached reading stays selected while anchor is held');
  deliverAnchor();
  await page.waitForTimeout(200);
  assert.equal(await stillReading(), true, 'revalidated reading keeps the same selected node');
  assert.equal(
    await page.getByText('Body of turn-6', { exact: true }).count(),
    0,
    'unconnected tail is not adjacent',
  );
  assert.deepEqual(positions, [{ kind: 'anchor', turn_id: 'turn-1' }], 'reconnect does not traverse the gap');
  const newOffset = await node.evaluate(
    (element) =>
      element.getBoundingClientRect().top - element.closest('.scroll-viewport').getBoundingClientRect().top,
  );
  assert.ok(Math.abs(newOffset - offset) <= 2, `reading position stays within 2px: ${offset} → ${newOffset}`);
  await page.evaluate(() => getSelection().removeAllRanges());
  await node.evaluate((element) => {
    const viewport = element.closest('.scroll-viewport');
    viewport.scrollTop = viewport.scrollHeight;
    viewport.dispatchEvent(new Event('scroll'));
  });
  if (failForward) {
    await page.getByRole('alert').filter({ hasText: 'Forward page failed' }).waitFor();
    assert.equal(await node.evaluate((element) => element.isConnected), true);
    await page.getByRole('button', { name: '重试' }).click();
  }
  try {
    await page.getByText('Body of turn-6', { exact: true }).waitFor({ timeout: 5000 });
  } catch (error) {
    console.error('positions', positions);
    throw error;
  }
  assert.deepEqual(positions, [
    { kind: 'anchor', turn_id: 'turn-1' },
    ...Array.from({ length: failForward ? 2 : 1 }, () => ({ kind: 'after', turn_id: 'turn-1' })),
  ]);
  assert.equal(await page.locator('[data-turn]').count(), 7);
  assert.deepEqual(writes, [], 'history reconnect does not replay writes');
  assert.deepEqual(errors, []);
  console.log(
    'reconnect preserves reading without gap traversal; ordinary after paging joins verified windows',
  );
} finally {
  await browser?.close();
  await server.close();
}
