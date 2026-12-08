import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mockTurnRpc } from './test-helpers.js';
import { FixtureMetadata } from './test-fixtures/rpc.js';

void test('mock RPC supplies a default handshake and permits explicit overrides', async () => {
  async function fixture(handler, options) {
    let connect, receive, resolveReply;
    const page = { routeWebSocket: async (_pattern, callback) => (connect = callback) };
    const sockets = await mockTurnRpc(page, handler, options);
    connect({
      send: (data) => resolveReply(JSON.parse(data)),
      onClose: () => {},
      onMessage: (callback) => (receive = callback),
    });
    const call = (method) =>
      new Promise((resolve) => {
        resolveReply = resolve;
        receive(JSON.stringify({ jsonrpc: '2.0', id: 1, method, params: { protocol_version: 22 } }));
      });
    return { call, sockets };
  }

  const ordinary = await fixture(({ method }) => {
    assert.equal(method, 'example');
    return 'handled';
  });
  assert.deepEqual((await ordinary.call('initialize')).result, {
    protocol_version: 22,
    instance_id: 'fixture-instance',
  });
  assert.equal((await ordinary.call('example')).result, 'handled');
  assert.deepEqual(
    ordinary.sockets.calls.map(({ method }) => method),
    ['initialize', 'example'],
  );

  const custom = await fixture(
    () => {
      throw new Error('rejected');
    },
    { initialize: false },
  );
  assert.equal((await custom.call('initialize')).error.message, 'rejected');
});

void test('branch results update metadata without overwriting a newer change', async () => {
  const metadata = new FixtureMetadata();
  const original = {
    id: 's',
    project_id: 'p',
    root_id: 's',
    selected_branch_id: 'old',
    revision: '1',
    child_count: 0,
  };
  const first = { ...original, selected_branch_id: 'new', revision: '2' };
  const newer = { ...first, selected_branch_id: 'other', revision: '3' };
  const branches = [{ id: 'new', session_id: 's', fork: null, head: null }];
  metadata.sessions.set(original.id, original);
  const gate = Promise.withResolvers();
  let connect, receive, sent;
  await mockTurnRpc(
    { routeWebSocket: async (_pattern, callback) => (connect = callback) },
    async ({ method }) => {
      if (method === 'session/fork') await gate.promise;
      return { session: first, branches, draft: null };
    },
    { metadata },
  );
  connect({
    send: (data) => (sent = JSON.parse(data)),
    onClose: () => {},
    onMessage: (callback) => (receive = callback),
  });
  const call = (method) => receive(JSON.stringify({ id: 1, method, params: { session_id: 's' } }));
  await call('branch/select');
  assert.deepEqual(metadata.read('session/read', { session_id: 's' }), first);
  assert.deepEqual(metadata.read('session/branches', { session_id: 's' }), branches);
  const pending = call('session/fork');
  metadata.sessions.set(newer.id, newer);
  gate.resolve();
  await pending;
  assert.deepEqual(sent.result, { session: first, branches, draft: null });
  assert.deepEqual(metadata.read('session/read', { session_id: 's' }), newer);
});

void test('a concurrent request cannot flush a subscription ACK before its batch completes', async () => {
  const blocked = Promise.withResolvers();
  const subscribed = Promise.withResolvers();
  const sent = [];
  let connect, receive;
  await mockTurnRpc({ routeWebSocket: async (_pattern, callback) => (connect = callback) }, ({ method }) => {
    if (method === 'subscription/subscribe') {
      subscribed.resolve();
      return null;
    }
    return method === 'wait' ? blocked.promise : null;
  });
  connect({
    send: (data) => sent.push(JSON.parse(data)),
    onClose: () => {},
    onMessage: (callback) => (receive = callback),
  });
  const request = (id, method, params = {}) => ({ jsonrpc: '2.0', id, method, params });
  const batch = receive(
    JSON.stringify([
      request(1, 'subscription/subscribe', { scope: { kind: 'projects' } }),
      request(2, 'wait'),
    ]),
  );
  await subscribed.promise;
  await receive(JSON.stringify(request(3, 'ping')));
  assert.deepEqual(
    sent.map(({ id }) => id),
    [3],
  );
  blocked.resolve(null);
  await batch;
  assert.deepEqual(
    sent[1].map(({ id }) => id),
    [1, 2],
  );
  assert.equal(sent[1][0].result, null);
  assert.equal(sent.length, 2);
});
