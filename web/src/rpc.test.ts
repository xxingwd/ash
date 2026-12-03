import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { RpcClient } from './rpc';
import { bandwidth } from './bandwidth';
import { Subscriptions } from './subscriptions';

class Socket {
  static OPEN = 1;
  static instances: Socket[] = [];
  readyState = 1;
  sent: { id: string; method: string; params: unknown }[] = [];
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  constructor() {
    Socket.instances.push(this);
  }
  send(text: string) {
    this.sent.push(JSON.parse(text));
  }
  close() {
    this.readyState = 3;
  }
  receive(value: object) {
    this.onmessage?.({ data: JSON.stringify(value) });
  }
  respond(result: unknown) {
    this.receive({ jsonrpc: '2.0', id: this.sent.at(-1)!.id, result });
  }
}
async function connect(client: RpcClient) {
  const connected = client.connect();
  const socket = Socket.instances.at(-1)!;
  socket.onopen?.();
  await Promise.resolve();
  socket.respond({ protocol_version: 21, instance_id: 'test-instance' });
  await connected;
  return socket;
}
beforeEach(() => {
  Socket.instances = [];
  vi.stubGlobal('WebSocket', Socket);
  vi.stubGlobal('location', { href: 'http://localhost/' });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('RPC connection boundaries', () => {
  it('requires protocol v21 and rejects obsolete versions', async () => {
    for (const protocol_version of [20, 19, 18, 17, 16, 15, 14, 13, 12, 11, 10, 8]) {
      const client = new RpcClient();
      const pending = client.connect();
      const rejected = expect(pending).rejects.toThrow('服务协议不匹配');
      const socket = Socket.instances.at(-1)!;
      socket.onopen?.();
      await Promise.resolve();
      expect(socket.sent.at(-1)).toMatchObject({ method: 'initialize', params: { protocol_version: 21 } });
      socket.respond({ protocol_version, instance_id: 'old-instance' });
      await rejected;
      expect(socket.readyState).toBe(3);
    }
  });

  it('reads Debug pages directly without an observation and propagates RPC errors', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const owner = new Subscriptions(client);
    const turns = owner.debugTurns('s', null, 'cursor');
    expect(socket.sent.at(-1)).toMatchObject({
      method: 'session/debugTurns',
      params: { session_id: 's', branch_id: null, before: 'cursor' },
    });
    const page = { branch_id: null, turns: [], before: null };
    expect(socket.sent.at(-1)?.params).toEqual({ session_id: 's', branch_id: null, before: 'cursor' });
    socket.respond(page);
    await expect(turns).resolves.toEqual(page);
    const position = { kind: 'latest' } as const;
    const items = owner.debugItems('s', 'b', 't', position);
    expect(socket.sent.at(-1)).toMatchObject({
      method: 'session/debugItems',
      params: { session_id: 's', branch_id: 'b', turn_id: 't', position },
    });
    expect(socket.sent.at(-1)?.params).toEqual({ session_id: 's', branch_id: 'b', turn_id: 't', position });
    const itemPage = { range: {}, items: [] };
    socket.respond(itemPage);
    await expect(items).resolves.toEqual(itemPage);
    const detail = owner.debugItemDetail('s', 'b', 'i');
    expect(socket.sent.at(-1)).toMatchObject({
      method: 'session/debugItemDetail',
      params: { session_id: 's', branch_id: 'b', item_id: 'i' },
    });
    expect(socket.sent.at(-1)?.params).toEqual({ session_id: 's', branch_id: 'b', item_id: 'i' });
    socket.receive({
      jsonrpc: '2.0',
      id: socket.sent.at(-1)!.id,
      error: { code: -32602, message: 'not visible' },
    });
    await expect(detail).rejects.toThrow('not visible');
    client.disconnect();
  });

  it('subscribes to a session without requesting a history snapshot', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const pending = client.subscribe({ kind: 'session', session_id: 's' }, () => {});
    expect(socket.sent.at(-1)?.params).toEqual({
      scope: { kind: 'session', session_id: 's' },
    });
    socket.respond(null);
    await pending;
    client.disconnect();
  });
  it('meters each raw frame once and ignores traffic from a replaced connection', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const before = bandwidth.sample();
    const request = client.call('model/list', { name: '中文🙂' });
    const text = JSON.stringify(socket.sent.at(-1));
    const response = [{ jsonrpc: '2.0', id: socket.sent.at(-1)!.id, result: null }];
    socket.receive(response);
    await request;
    const after = bandwidth.sample();
    const encoder = new TextEncoder();
    expect(after.sent - before.sent).toBe(encoder.encode(text).byteLength);
    expect(after.received - before.received).toBe(encoder.encode(JSON.stringify(response)).byteLength);
    client.disconnect();
    socket.receive(response);
    expect(bandwidth.sample().received).toBe(after.received);
  });

  it('dispatches scope events even before subscribe resolves and unsubscribes by scope', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const scope = { kind: 'projects' } as const;
    const seen: string[] = [];
    const subscription = client.subscribe(scope, (event) => seen.push(event.kind));
    socket.receive({
      jsonrpc: '2.0',
      method: 'event',
      params: { scope, event: { kind: 'projects_changed' } },
    });
    expect(seen).toEqual(['projects_changed']);
    socket.respond(null);
    await subscription;
    const release = client.unsubscribe(scope);
    expect(socket.sent.at(-1)).toMatchObject({ method: 'subscription/unsubscribe', params: { scope } });
    socket.respond(null);
    await release;
    client.disconnect();
  });

  it('orders release and re-subscribe of the same scope while ACK is delayed', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const scope = { kind: 'projects' } as const;
    const first = client.subscribe(scope, () => {});
    const release = client.unsubscribe(scope);
    const seen: string[] = [];
    const second = client.subscribe(scope, (event) => seen.push(event.kind));
    expect(
      socket.sent.filter((call) => call.method.startsWith('subscription/')).map((call) => call.method),
    ).toEqual(['subscription/subscribe']);
    socket.respond(null);
    await first;
    await vi.waitFor(() => expect(socket.sent.at(-1)?.method).toBe('subscription/unsubscribe'));
    socket.respond(null);
    await release;
    await vi.waitFor(() => expect(socket.sent.at(-1)?.method).toBe('subscription/subscribe'));
    socket.receive({
      jsonrpc: '2.0',
      method: 'event',
      params: { scope, event: { kind: 'projects_changed' } },
    });
    expect(seen).toEqual(['projects_changed']);
    socket.respond(null);
    await second;
    client.disconnect();
  });
  it('preserves observation termination diagnostics when the socket closes', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const pending = client.call('model/list');
    // Observation termination does not determine whether an in-flight business write committed.
    const rejected = expect(pending).rejects.toMatchObject({ kind: 'OutcomeUnknown' });
    socket.receive({
      jsonrpc: '2.0',
      method: 'observation/closed',
      params: {
        kind: 'ItemTooLarge',
        message: 'public item item-42 exceeds the read budget',
        item_id: 'item-42',
      },
    });
    socket.onclose?.();
    await rejected;
    expect(client.terminalError).toMatchObject({
      kind: 'ItemTooLarge',
      message: '观察已终止：ItemTooLarge — public item item-42 exceeds the read budget',
    });
    expect(socket.sent.map((call) => call.method)).toEqual(['initialize', 'model/list']);
    client.disconnect();
  });

  it('reports an unknown outcome on disconnect and ignores the replaced socket without retrying work', async () => {
    const client = new RpcClient();
    const old = await connect(client);
    const request = client.call('session/send', {
      branch_id: 'branch',
      input_item_id: 'fixed-input',
      mode: 'followup',
      input: { content: [{ kind: 'text', text: 'hello' }] },
    });
    const rejected = expect(request).rejects.toMatchObject({ kind: 'OutcomeUnknown' });
    client.disconnect();
    await rejected;
    const current = await connect(client);
    old.onclose?.();
    old.respond(null);
    expect(client.connected).toBe(true);
    expect(current.sent.map((call) => call.method)).toEqual(['initialize']);
    const next = client.call('model/list');
    current.respond({ current: 'model' });
    expect(await next).toEqual({ current: 'model' });
    client.disconnect();
  });
});
