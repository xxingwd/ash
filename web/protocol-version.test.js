// Test the real handshake against an explicitly supplied isolated fixture.
import assert from 'node:assert/strict';

const base = process.env.ASH_WEB_TEST_URL;
assert.ok(base, 'Set ASH_WEB_TEST_URL to the isolated v22 fixture');

async function withSocket(run) {
  const socket = new WebSocket(`${base.replace(/^http/, 'ws')}/rpc`);
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  let id = 0;
  const call = (method, params) =>
    new Promise((resolve) => {
      const requestId = ++id;
      socket.onmessage = ({ data }) => {
        const response = JSON.parse(data);
        if (response.id === requestId) resolve(response);
      };
      socket.send(JSON.stringify({ jsonrpc: '2.0', id: requestId, method, params }));
    });
  try {
    await run(call);
  } finally {
    socket.close();
  }
}

await withSocket(async (call) => {
  for (const protocol_version of [21, 20, 19, 18, 17, 16, 15, 14, 13, 0]) {
    const rejected = await call('initialize', { protocol_version });
    assert.equal(rejected.error?.code, -32602);
    assert.match(rejected.error.message, /unsupported protocol version/);
    const gated = await call('model/list', {});
    assert.equal(gated.error?.code, -32600, 'failed initialization must not grant RPC access');
  }
  const accepted = await call('initialize', { protocol_version: 22 });
  assert.equal(accepted.result?.protocol_version, 22);
  assert.ok(accepted.result.instance_id);
});
console.log('Protocol v22 accepted; v21 and older rejected without granting access.');
