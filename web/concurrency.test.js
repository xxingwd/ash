import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory?.startsWith('/tmp/'), 'Use the isolated browser fixture with a release host');

async function connect() {
  const socket = new WebSocket(base.replace(/^http/, 'ws') + '/rpc');
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  let serial = 0,
    notifications = 0;
  const pending = new Map(),
    completed = new Map(),
    settled = new Map(),
    waiters = new Map(),
    branches = new Map();
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.method === 'event') {
      notifications++;
      const event = message.params.event;
      if (event.kind === 'session_changed') {
        const session_id = event.session_id;
        const idle = settled.get(session_id);
        if (idle)
          void call('session/read', { session_id })
            .then(({ active_turn_id, dispatch_enabled, queued }) => {
              if (!active_turn_id && !dispatch_enabled && queued === 0) idle.resolve();
            })
            .catch(idle.reject);
      }
      if (event.kind === 'turn_changed') {
        const { session_id, turn_id } = event;
        const branch_id = branches.get(session_id);
        if (branch_id)
          void call('session/history', {
            session_id,
            branch_id,
            position: { kind: 'anchor', turn_id },
            limit: 1,
          })
            .then(({ turns }) => {
              const turn = turns.find((value) => value.id === turn_id);
              assert.ok(turn, `missing changed turn ${turn_id}`);
              if (turn.state.kind === 'finished') {
                completed.set(session_id, turn.state);
                waiters.get(session_id)?.resolve(turn.state);
              }
            })
            .catch((error) => waiters.get(session_id)?.reject(error));
      }
    } else {
      const promise = pending.get(message.id);
      pending.delete(message.id);
      if (message.error) promise?.reject(new Error(message.error.message));
      else promise?.resolve(message.result);
    }
  };
  const call = (method, params) =>
    new Promise((resolve, reject) => {
      const id = String(++serial);
      pending.set(id, { resolve, reject });
      socket.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
    });
  await call('initialize', { protocol_version: 22 });
  return {
    call,
    end: (id) =>
      completed.has(id)
        ? Promise.resolve(completed.get(id))
        : new Promise((resolve, reject) => waiters.set(id, { resolve, reject })),
    setBranch: (session, branch) => branches.set(session, branch),
    waitForIdle: (session) => {
      const idle = Promise.withResolvers();
      settled.set(session, idle);
      return idle.promise;
    },
    notifications: () => notifications,
    close: () => socket.close(),
  };
}

async function processUsage() {
  const pid = process.env.ASH_WEB_FIXTURE_PID;
  if (!pid) return null;
  const stat = (await readFile(`/proc/${pid}/stat`, 'utf8')).split(') ')[1].trim().split(/\s+/);
  const status = await readFile(`/proc/${pid}/status`, 'utf8');
  return {
    rss_kib: Number(status.match(/^VmRSS:\s+(\d+)/m)[1]),
    cpu_ticks: Number(stat[11]) + Number(stat[12]),
  };
}
const percentile = (values, fraction) =>
  Math.round([...values].sort((a, b) => a - b)[Math.ceil(values.length * fraction) - 1] * 100) / 100;
const timeout = setTimeout(() => {
  console.error('Concurrency fixture exceeded 30 seconds');
  process.exit(1);
}, 30_000);
try {
  for (const count of [1, 10]) {
    const peers = await Promise.all(Array.from({ length: count }, connect));
    try {
      const project = await peers[0].call('project/create', { directory });
      const enqueue = [],
        terminal = [];
      const before = await processUsage();
      await Promise.all(
        peers.map(async (peer) => {
          const session_id = randomUUID();
          await peer.call('session/create', { session_id, project_id: project.id });
          await peer.call('subscription/subscribe', { scope: { kind: 'session', session_id } });
          const started = performance.now();
          const ended = peer.end(session_id);
          const metadata = await peer.call('session/read', { session_id });
          const branch_id = metadata.selected_branch_id;
          peer.setBranch(session_id, branch_id);
          const idle = peer.waitForIdle(session_id);
          await peer.call('session/send', {
            mode: 'followup',
            branch_id,
            input_item_id: randomUUID(),
            input: { content: [{ kind: 'text', text: 'concurrency' }] },
          });
          enqueue.push(performance.now() - started);
          const turn = await ended;
          terminal.push(performance.now() - started);
          assert.equal(turn.result.kind, 'stopped');
          const page = await peer.call('session/history', {
            session_id,
            branch_id,
            position: { kind: 'latest' },
          });
          assert.deepEqual(
            page.items.filter((item) => item.body.kind === 'message').map((item) => item.body.source.kind),
            ['user', 'assistant'],
          );
          await idle;
        }),
      );
      const settled = await processUsage();
      const events = peers.map((peer) => peer.notifications());
      // A test-only idle interval measures silence; production scheduling has no timer scan.
      await delay(1000);
      assert.deepEqual(
        peers.map((peer) => peer.notifications()),
        events,
      );
      const idle = await processUsage();
      console.log(
        JSON.stringify({
          clients: count,
          sessions: count,
          enqueue_p50_ms: percentile(enqueue, 0.5),
          enqueue_p95_ms: percentile(enqueue, 0.95),
          terminal_p95_ms: percentile(terminal, 0.95),
          rss_before_kib: before?.rss_kib,
          rss_settled_kib: settled?.rss_kib,
          rss_idle_kib: idle?.rss_kib,
          idle_cpu_ticks: idle && settled ? idle.cpu_ticks - settled.cpu_ticks : null,
        }),
      );
    } finally {
      peers.forEach((peer) => peer.close());
    }
  }
} finally {
  clearTimeout(timeout);
}
