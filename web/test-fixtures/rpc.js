const protocolVersion = 22;

export async function rpcCall(base, method, params = {}) {
  const socket = new WebSocket(base.replace(/^http/, 'ws') + '/rpc');
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  let serial = 0;
  const call = (method, params) =>
    new Promise((resolve, reject) => {
      const id = ++serial;
      socket.onmessage = (event) => {
        const result = JSON.parse(event.data);
        if (result.id !== id) return;
        if (result.error) reject(new Error(result.error.message));
        else resolve(result.result);
      };
      socket.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
    });
  try {
    await call('initialize', { protocol_version: protocolVersion });
    return await call(method, params);
  } finally {
    socket.close();
  }
}
