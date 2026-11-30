import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mockTurnRpc } from './test-helpers.js';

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
        receive(JSON.stringify({ jsonrpc: '2.0', id: 1, method, params: { protocol_version: 19 } }));
      });
    return { call, sockets };
  }

  const ordinary = await fixture(({ method }) => {
    assert.equal(method, 'example');
    return 'handled';
  });
  assert.deepEqual((await ordinary.call('initialize')).result, {
    protocol_version: 19,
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

void test('a concurrent request cannot flush a snapshot before its batch acknowledgement', async () => {
  const blocked = Promise.withResolvers();
  const subscribed = Promise.withResolvers();
  const sent = [];
  let connect, receive;
  await mockTurnRpc({ routeWebSocket: async (_pattern, callback) => (connect = callback) }, ({ method }) => {
    if (method === 'subscription/subscribe') {
      subscribed.resolve();
      return { subscription_id: 'sub', snapshot: { scope: { kind: 'projects' } } };
    }
    return method === 'wait' ? blocked.promise : null;
  });
  connect({
    send: (data) => sent.push(JSON.parse(data)),
    onClose: () => {},
    onMessage: (callback) => (receive = callback),
  });
  const request = (id, method) => ({ jsonrpc: '2.0', id, method });
  const batch = receive(JSON.stringify([request(1, 'subscription/subscribe'), request(2, 'wait')]));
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
  assert.equal(sent[2].method, 'snapshot');
  assert.equal(sent[2].params.subscription_id, 'sub');
});
