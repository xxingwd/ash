import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { RpcClient } from './rpc';
import type { Snapshot } from './protocol';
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
function snapshotFor(scope: Snapshot['scope']): Snapshot {
  return {
    scope,
    history: null,
    queue_next: null,
    queue_range_id: null,
    projects: [],
    sessions: [],
    branches: [],
    turns: [],
    items: [],
  };
}

async function connect(client: RpcClient) {
  const connected = client.connect();
  const socket = Socket.instances.at(-1)!;
  socket.onopen?.();
  await Promise.resolve();
  socket.respond({ protocol_version: 19, instance_id: 'test-instance' });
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
  it('requires protocol v19 and rejects obsolete versions', async () => {
    for (const protocol_version of [18, 17, 16, 15, 14, 13, 12, 11, 10, 8]) {
      const client = new RpcClient();
      const pending = client.connect();
      const rejected = expect(pending).rejects.toThrow('服务协议不匹配');
      const socket = Socket.instances.at(-1)!;
      socket.onopen?.();
      await Promise.resolve();
      expect(socket.sent.at(-1)).toMatchObject({ method: 'initialize', params: { protocol_version: 19 } });
      socket.respond({ protocol_version, instance_id: 'old-instance' });
      await rejected;
      expect(socket.readyState).toBe(3);
    }
  });

  it('requests five messages in the initial session subscription', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const pending = client.subscribe(
      { kind: 'session', session_id: 's' },
      () => {},
      () => {},
    );
    expect(socket.sent.at(-1)?.params).toEqual({
      scope: { kind: 'session', session_id: 's' },
      history_limit: 5,
    });
    socket.respond({ subscription_id: '1' });
    socket.receive({ jsonrpc: '2.0', method: 'snapshot', params: { subscription_id: '1', snapshot: {} } });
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

  it('rejects a subscription when installing its snapshot throws', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const subscription = client.subscribe(
      { kind: 'projects' },
      () => {
        throw new Error('Invalid snapshot');
      },
      () => {},
    );
    const rejected = expect(subscription).rejects.toThrow('Invalid snapshot');
    socket.respond({ subscription_id: '1' });
    socket.receive({ jsonrpc: '2.0', method: 'snapshot', params: { subscription_id: '1', snapshot: {} } });
    await rejected;
    expect(socket.readyState).toBe(3);
    client.disconnect();
  });

  it('installs the snapshot before the next notification can arrive', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    const seen: string[] = [];
    const snapshot = snapshotFor({ kind: 'projects' });
    const subscription = client.subscribe(
      snapshot.scope,
      () => seen.push('snapshot'),
      () => seen.push('change'),
    );
    socket.respond({ subscription_id: '1' });
    socket.receive({ jsonrpc: '2.0', method: 'snapshot', params: { subscription_id: '1', snapshot } });
    socket.receive({
      jsonrpc: '2.0',
      method: 'event',
      params: { subscription_id: '1', event: { kind: 'session_deleted', session_id: 'removed' } },
    });
    expect(seen).toEqual(['snapshot', 'change']);
    expect(await subscription).toBe('1');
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

  it.each(['initial snapshot', 'read page'])('recovers exactly once after a missing %s', async (missing) => {
    vi.useFakeTimers();
    const client = new RpcClient();
    const socket = await connect(client);
    const observations = new Subscriptions(client);
    const disconnected = vi.fn(() => observations.reset());
    client.onDisconnect = disconnected;
    const scope = { kind: 'session', session_id: 'agent' } as const;
    const lease = observations.retain(scope);
    const ready = lease.ready;
    let failed: Promise<unknown>;
    if (missing === 'initial snapshot') {
      failed = expect(ready).rejects.toThrow('初始页面超时');
      socket.respond({ subscription_id: '1' });
    } else {
      socket.respond({ subscription_id: '1' });
      const snapshot = snapshotFor(scope);
      socket.receive({ jsonrpc: '2.0', method: 'snapshot', params: { subscription_id: '1', snapshot } });
      await ready;
      failed = expect(observations.queue('agent', 'branch', null)).rejects.toThrow('读取页面超时');
      await vi.advanceTimersByTimeAsync(0);
      expect(socket.sent.at(-1)?.method).toBe('session/queue');
      socket.respond(null);
    }
    await vi.advanceTimersByTimeAsync(1);
    const write = expect(client.call('session/send')).rejects.toMatchObject({ kind: 'OutcomeUnknown' });
    await vi.advanceTimersByTimeAsync(119999);
    await Promise.all([failed, write]);
    expect(disconnected).toHaveBeenCalledTimes(1);
    expect(client.connected).toBe(false);
    socket.onclose?.();
    expect(disconnected).toHaveBeenCalledTimes(1);
    const replacement = await connect(client);
    expect(replacement.sent.map((call) => call.method)).toEqual(['initialize']);
    lease.release();
    client.disconnect();
    replacement.onclose?.();
    expect(disconnected).toHaveBeenCalledTimes(1);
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
