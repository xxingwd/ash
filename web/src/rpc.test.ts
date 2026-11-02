import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RpcClient } from './rpc';
import type { Snapshot } from './protocol';
import { bandwidth } from './bandwidth';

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
  socket.respond({ protocol_version: 8, instance_id: 'test-instance' });
  await connected;
  return socket;
}
beforeEach(() => {
  Socket.instances = [];
  vi.stubGlobal('WebSocket', Socket);
  vi.stubGlobal('location', { href: 'http://localhost/' });
});
afterEach(() => vi.unstubAllGlobals());

describe('RPC connection boundaries', () => {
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
    const snapshot: Snapshot = {
      history: null,
      queue_next: null,
      queue_range_id: null,
      communications: { entries: [], before: null },
      scope: { kind: 'projects' },
      projects: [],
      sessions: [],
      branches: [],
      messages: [],
    };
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
      params: { subscription_id: '1', event: { kind: 'preferences', model: 'model' } },
    });
    expect(seen).toEqual(['snapshot', 'change']);
    expect(await subscription).toBe('1');
    client.disconnect();
  });

  it('reports an unknown outcome on disconnect and ignores the replaced socket without retrying work', async () => {
    const client = new RpcClient();
    const old = await connect(client);
    const request = client.call('session/send', { entry_id: 'fixed-input' });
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
