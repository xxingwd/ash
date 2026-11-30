const protocolVersion = 19;

export async function mockTurnRpc(page, handler, { initialize = true } = {}) {
  const sockets = new Set();
  sockets.calls = [];
  await page.routeWebSocket('**/rpc', (socket) => {
    sockets.add(socket);
    socket.onClose(() => sockets.delete(socket));
    socket.onMessage(async (raw) => {
      const request = JSON.parse(String(raw));
      const snapshots = [];
      const reply = async (call) => {
        if (!Object.hasOwn(call, 'id')) return null;
        sockets.calls.push(call);
        const response = { jsonrpc: '2.0', id: call.id };
        try {
          if (call.method === 'subscription/releaseRange') return { ...response, result: null };
          if (call.method === 'initialize' && initialize)
            return {
              ...response,
              result: { protocol_version: protocolVersion, instance_id: 'fixture-instance' },
            };
          const result = await handler(call, socket);
          if (call.method === 'subscription/subscribe' && result?.snapshot) {
            const { snapshot, subscription_id } = result;
            snapshots.push({ subscription_id, snapshot });
            return { ...response, result: { subscription_id } };
          }
          return { ...response, result };
        } catch (error) {
          return {
            ...response,
            error: { code: -32000, message: error.message, data: { kind: error.kind || 'Conflict' } },
          };
        }
      };
      if (Array.isArray(request)) {
        const results = (await Promise.all(request.map(reply))).filter(Boolean);
        if (results.length) socket.send(JSON.stringify(results));
      } else {
        const response = await reply(request);
        if (response) socket.send(JSON.stringify(response));
      }
      for (const snapshot of snapshots) notify(socket, 'snapshot', snapshot);
    });
  });
  return sockets;
}

export function notify(socket, method, params) {
  socket.send(JSON.stringify({ jsonrpc: '2.0', method, params }));
}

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
