import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { RpcClient } from './rpc';
import { bandwidth } from './bandwidth';
import { bindCatalog } from './session-catalog';
import { bindSession } from './session-client';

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
  socket.respond({ protocol_version: 24, instance_id: 'test-instance' });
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
  it('requires protocol v24 and rejects obsolete versions', async () => {
    for (const protocol_version of [23, 22, 21, 20, 19, 18, 17, 16, 15, 14, 13, 12, 11, 10, 8]) {
      const client = new RpcClient();
      const pending = client.connect();
      const rejected = expect(pending).rejects.toThrow('服务协议不匹配');
      const socket = Socket.instances.at(-1)!;
      socket.onopen?.();
      await Promise.resolve();
      expect(socket.sent.at(-1)).toMatchObject({ method: 'initialize', params: { protocol_version: 24 } });
      socket.respond({ protocol_version, instance_id: 'old-instance' });
      await rejected;
      expect(socket.readyState).toBe(3);
    }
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

  it('classifies a timed-out dispatched write as unknown, not rejected', async () => {
    const client = new RpcClient();
    const socket = await connect(client);
    vi.useFakeTimers();
    const pending = client.call('session/send', {
      branch_id: 'branch',
      input_item_id: 'fixed-input',
      mode: 'followup',
      input: { content: [{ kind: 'text', text: 'same request' }] },
    });
    expect(socket.sent.at(-1)).toMatchObject({
      method: 'session/send',
      params: { input_item_id: 'fixed-input' },
    });
    const rejected = expect(pending).rejects.toMatchObject({ kind: 'OutcomeUnknown' });
    await vi.advanceTimersByTimeAsync(120000);
    await rejected;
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

it('switches away from a pending session detail watch without disturbing the catalog', async () => {
  const client = new RpcClient();
  const socket = await connect(client);
  const catalog = bindCatalog(client);
  const catalogOpen = catalog.open();
  const snapshot = { watch_id: 'catalog', seq: '0', bots: [], projects: [], sessions: [] };
  socket.receive([
    { jsonrpc: '2.0', id: socket.sent.at(-1)!.id, result: snapshot },
    { jsonrpc: '2.0', method: 'watch.events', params: { watch_id: 'catalog', seq: '1', events: [] } },
  ]);
  await catalogOpen;
  expect(catalog.snapshot()?.seq).toBe('1');
  const first = bindSession(client, { session_id: 'first', branch_id: 'a' });
  const opening = first.open();
  const request = socket.sent.at(-1)!;
  first.dispose();
  const next = bindSession(client, { session_id: 'second', branch_id: 'b' });
  const nextOpening = next.open();
  expect(socket.sent.at(-1)).toMatchObject({
    method: 'watch/open',
    params: { kind: 'session', session_id: 'second', branch_id: 'b' },
  });
  socket.respond({
    watch_id: 'next',
    seq: '0',
    live_items: [],
    state: { session: { id: 'second', selected_branch_id: 'b' }, history_head: null, tail_closed: true },
  });
  await nextOpening;
  socket.receive({ jsonrpc: '2.0', id: request.id, result: { watch_id: 'late' } });
  await opening;
  expect(socket.sent.at(-1)).toMatchObject({ method: 'watch/close', params: { watch_id: 'late' } });
  socket.respond(null);
  expect(first.ready()).toBe(false);
  expect(next.ready()).toBe(true);
  expect(catalog.ready()).toBe(true);
  expect(socket.sent.filter((call) => call.method === 'watch/close').map(({ params }) => params)).toEqual([
    { watch_id: 'late' },
  ]);
  catalog.dispose();
  client.disconnect();
});

async function openReply() {
  const client = new RpcClient();
  const socket = await connect(client);
  const session = bindSession(client, { session_id: 's', branch_id: 'b' });
  const opening = session.open();
  socket.respond({
    watch_id: 'w',
    seq: '0',
    live_items: [],
    state: { session: { id: 's', selected_branch_id: 'b' }, history_head: null, tail_closed: true },
  });
  await opening;
  const row = {
    id: 'answer',
    position: 1n,
    kind: 'message' as const,
    value: () =>
      ({
        kind: 'committed',
        item: {
          id: 'answer',
          position: '1',
          kind: 'message',
          source: { kind: 'assistant' },
          content: [{ kind: 'text', text: 'prefix', truncated: true }],
          submission: null,
          reply_to: null,
        },
      }) as const,
  };
  return { client, socket, session, row };
}

it('shares a pending reply read with copy and permits a fresh read after failure', async () => {
  const { client, socket, session, row } = await openReply();
  const read = () => session.message.read(row, session.message.epoch()!, true);
  const display = read();
  const copy = session.copyAssistant(row, true);
  expect(socket.sent.filter((call) => call.method === 'session/itemDetail')).toHaveLength(1);
  socket.receive({ jsonrpc: '2.0', id: socket.sent.at(-1)!.id, error: { code: -32603, message: 'failed' } });
  await Promise.all([display, copy].map((promise) => expect(promise).rejects.toThrow('failed')));
  const retry = read();
  expect(socket.sent.filter((call) => call.method === 'session/itemDetail')).toHaveLength(2);
  socket.respond({ kind: 'message', item_id: row.id, texts: [{ index: 0, text: 'prefix and more' }] });
  await expect(retry).resolves.toBe('prefix and more');
  session.dispose();
  socket.respond(null);
  client.disconnect();
});

it('discards a late item detail after the session watch is disposed', async () => {
  const { client, socket, session, row } = await openReply();
  const pending = session.message.read(row, session.message.epoch()!, true);
  const request = socket.sent.at(-1)!;
  expect(request.method).toBe('session/itemDetail');
  session.dispose();
  socket.receive({
    jsonrpc: '2.0',
    id: request.id,
    result: { kind: 'message', item_id: row.id, texts: [{ index: 0, text: 'prefix and more' }] },
  });
  await expect(pending).resolves.toBeUndefined();
  expect(socket.sent.filter((call) => call.method === 'session/itemDetail')).toHaveLength(1);
  socket.respond(null);
  client.disconnect();
});

it('reopens a gapped watch on the same socket and ignores details from its predecessor', async () => {
  const { client, socket, session, row } = await openReply();
  vi.useFakeTimers();
  const epoch = session.message.epoch()!;
  const pending = session.message.read(row, epoch, true);
  const request = socket.sent.at(-1)!;
  socket.receive({ jsonrpc: '2.0', method: 'watch.events', params: { watch_id: 'w', seq: '2', events: [] } });
  expect(session.ready()).toBe(false);
  expect(socket.sent.at(-1)).toMatchObject({ method: 'watch/close', params: { watch_id: 'w' } });
  socket.respond(null);
  await vi.advanceTimersByTimeAsync(250);
  expect(socket.sent.at(-1)).toMatchObject({
    method: 'watch/open',
    params: { kind: 'session', session_id: 's', branch_id: 'b' },
  });
  socket.respond({
    watch_id: 'next',
    seq: '0',
    live_items: [],
    state: { session: { id: 's', selected_branch_id: 'b' }, history_head: null, tail_closed: true },
  });
  expect(session.ready()).toBe(true);
  expect(session.message.epoch()).not.toBe(epoch);
  socket.receive({
    jsonrpc: '2.0',
    id: request.id,
    result: { kind: 'message', item_id: row.id, texts: [{ index: 0, text: 'stale' }] },
  });
  await expect(pending).resolves.toBeUndefined();
  expect(Socket.instances).toHaveLength(1);
  session.dispose();
  socket.respond(null);
  client.disconnect();
});

it.each(['NotFound', 'Forbidden', 'StorageUnavailable'])(
  'does not reopen a watch closed for %s',
  async (reason) => {
    const { client, socket, session } = await openReply();
    vi.useFakeTimers();
    socket.receive({ jsonrpc: '2.0', method: 'watch.closed', params: { watch_id: 'w', reason } });
    await vi.advanceTimersByTimeAsync(5000);
    expect(session.fault()?.kind).toBe(reason);
    expect(socket.sent.filter((request) => request.method === 'watch/open')).toHaveLength(1);
    session.dispose();
    client.disconnect();
  },
);

it('stops after three overloaded replacements without a valid batch', async () => {
  const { client, socket, session } = await openReply();
  vi.useFakeTimers();
  for (const delay of [250, 500, 1000]) {
    socket.receive({
      jsonrpc: '2.0',
      method: 'watch.closed',
      params: { watch_id: 'w', reason: 'Overloaded' },
    });
    await vi.advanceTimersByTimeAsync(delay);
    socket.respond({
      watch_id: 'w',
      seq: '0',
      live_items: [],
      state: { session: { id: 's', selected_branch_id: 'b' }, history_head: null, tail_closed: true },
    });
    await vi.advanceTimersByTimeAsync(0);
  }
  socket.receive({ jsonrpc: '2.0', method: 'watch.closed', params: { watch_id: 'w', reason: 'Overloaded' } });
  await vi.advanceTimersByTimeAsync(5000);
  expect(socket.sent.filter((request) => request.method === 'watch/open')).toHaveLength(4);
  expect(session.fault()?.kind).toBe('Overloaded');
  session.dispose();
  client.disconnect();
});

async function openingWithHistory() {
  const client = new RpcClient();
  const socket = await connect(client);
  vi.useFakeTimers();
  const session = bindSession(client, { session_id: 's', branch_id: 'b' });
  const opening = session.open();
  socket.respond({
    watch_id: 'w',
    seq: '0',
    live_items: [],
    state: { session: { id: 's', selected_branch_id: 'b' }, history_head: '9', tail_closed: true },
  });
  await vi.advanceTimersByTimeAsync(0);
  const overload = () => {
    const request = socket.sent.at(-1)!;
    expect(request).toMatchObject({ method: 'session/history', params: { through: '9' } });
    socket.receive({
      jsonrpc: '2.0',
      id: request.id,
      error: { code: -32000, message: 'busy', data: { kind: 'Overloaded' } },
    });
  };
  return { client, socket, session, opening, overload };
}

it('keeps the watch and fixed history cut during overload', async () => {
  const { client, socket, session, opening, overload } = await openingWithHistory();
  overload();
  await vi.advanceTimersByTimeAsync(250);
  expect(socket.sent.map((call) => call.method)).toEqual([
    'initialize',
    'watch/open',
    'session/history',
    'session/history',
  ]);
  expect(socket.sent.at(-1)!.params).toEqual(socket.sent.at(-2)!.params);
  socket.respond({ items: [{ id: 'm', position: '9', kind: 'message' }], through: '9', more: false });
  await opening;
  expect(session.rows().map((row) => row.id)).toEqual(['m']);
  expect(session.ready()).toBe(true);
  session.dispose();
  socket.respond(null);
  client.disconnect();
});

it('reports persistent history overload and releases the watch', async () => {
  const { client, socket, session, opening, overload } = await openingWithHistory();
  const failed = expect(opening).rejects.toMatchObject({ kind: 'Overloaded' });
  for (const delay of [250, 500, 1000]) {
    overload();
    await vi.advanceTimersByTimeAsync(delay);
  }
  overload();
  await failed;
  expect(session.fault()?.kind).toBe('Overloaded');
  expect(session.ready()).toBe(false);
  expect(socket.sent.at(-1)!.method).toBe('watch/close');
  socket.respond(null);
  session.dispose();
  client.disconnect();
});

it('drops a pending history retry when the session is disposed', async () => {
  const { client, socket, session, opening, overload } = await openingWithHistory();
  overload();
  await vi.advanceTimersByTimeAsync(0);
  session.dispose();
  socket.respond(null);
  await vi.advanceTimersByTimeAsync(5000);
  await opening;
  expect(socket.sent.filter((call) => call.method === 'session/history')).toHaveLength(1);
  client.disconnect();
});

it('shares an older page read and retries the same boundary once after failure', async () => {
  const { client, socket, session, opening } = await openingWithHistory();
  socket.respond({ items: [{ id: 'last', position: '9', kind: 'message' }], through: '9', more: true });
  await opening;
  const place = vi.fn((apply: () => void) => apply());
  const first = session.loadOlder(place);
  expect(session.loadOlder(place)).toBe(first);
  const request = socket.sent.at(-1)!;
  expect(request.params).toMatchObject({ before: '9', through: '9' });
  socket.receive({ jsonrpc: '2.0', id: request.id, error: { code: -32603, message: 'failed' } });
  await expect(first).rejects.toThrow('failed');
  expect(place).not.toHaveBeenCalled();
  const retry = session.loadOlder(place);
  expect(socket.sent.at(-1)!.params).toEqual(request.params);
  socket.respond({ items: [{ id: 'first', position: '1', kind: 'message' }], through: '9', more: false });
  await retry;
  expect(place).toHaveBeenCalledOnce();
  expect(session.rows().map((row) => row.id)).toEqual(['first', 'last']);
  expect(session.canLoadOlder()).toBe(false);
  session.dispose();
  socket.respond(null);
  client.disconnect();
});

it('ignores a delayed history retry after a sequence gap replaces the watch', async () => {
  const { client, socket, session, opening, overload } = await openingWithHistory();
  overload();
  await vi.advanceTimersByTimeAsync(0);
  socket.receive({ jsonrpc: '2.0', method: 'watch.events', params: { watch_id: 'w', seq: '2', events: [] } });
  socket.respond(null);
  await vi.advanceTimersByTimeAsync(250);
  await opening;
  expect(socket.sent.at(-1)!.method).toBe('watch/open');
  socket.respond({
    watch_id: 'replacement',
    seq: '0',
    live_items: [],
    state: { session: { id: 's', selected_branch_id: 'b' }, history_head: '12', tail_closed: true },
  });
  await vi.advanceTimersByTimeAsync(0);
  expect(socket.sent.at(-1)!.params).toMatchObject({ through: '12' });
  socket.respond({ items: [{ id: 'new', position: '12', kind: 'message' }], through: '12', more: false });
  await vi.advanceTimersByTimeAsync(5000);
  expect(socket.sent.filter((call) => call.method === 'session/history')).toHaveLength(2);
  expect(session.rows().map((row) => row.id)).toEqual(['new']);
  session.dispose();
  socket.respond(null);
  client.disconnect();
});
