import { afterEach, expect, it, vi } from 'vite-plus/test';
import { createRoot } from 'solid-js';
import { createTerminalConnection } from './terminal-connection';

class Socket {
  static OPEN = 1;
  static instances: Socket[] = [];
  readyState = 0;
  binaryType = '';
  send = vi.fn();
  close = vi.fn(() => {
    this.readyState = 3;
  });
  onopen?: () => void;
  onmessage?: (event: { data: ArrayBuffer | string }) => void;
  onerror?: () => void;
  onclose?: () => void;
  constructor(public url: URL) {
    Socket.instances.push(this);
  }
  open() {
    this.readyState = Socket.OPEN;
    this.onopen?.();
  }
  receive(data: ArrayBuffer | string) {
    this.onmessage?.({ data });
  }
  serverClose() {
    this.readyState = 3;
    this.onclose?.();
  }
}

type Options = Parameters<typeof createTerminalConnection>[0];

function setup(overrides: Partial<Options> = {}) {
  const listeners = new Map<string, () => void>();
  vi.stubGlobal('WebSocket', Socket);
  vi.stubGlobal('location', { href: 'http://localhost/', protocol: 'http:' });
  vi.stubGlobal('window', {
    addEventListener: (name: string, listener: () => void) => listeners.set(name, listener),
    removeEventListener: (name: string) => listeners.delete(name),
  });
  const consumed: (() => void)[] = [];
  let dispose!: () => void;
  const connection = createRoot((cleanup) => {
    dispose = cleanup;
    return createTerminalConnection({
      identity: { project_id: 'project', terminal_id: 'terminal' },
      initialize: async () => {},
      proposedSize: () => ({ cols: 100, rows: 30 }),
      applySize: () => {},
      output: (_bytes, done) => consumed.push(done),
      connecting: () => {},
      ready: () => {},
      detached: () => {},
      ...overrides,
    });
  });
  return { connection, consumed, dispose, listeners };
}

function connectReady() {
  const socket = Socket.instances.at(-1)!;
  socket.open();
  socket.receive(JSON.stringify({ type: 'ready' }));
  socket.receive(JSON.stringify({ type: 'size', cols: 100, rows: 30 }));
  return socket;
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  Socket.instances = [];
});

it('sends fitted dimensions before ready and keeps early input until ready', async () => {
  vi.useFakeTimers();
  const { connection } = setup();
  connection.connect();
  await vi.advanceTimersByTimeAsync(0);
  const socket = Socket.instances[0];
  expect(socket.url.searchParams.get('project_id')).toBe('project');
  expect(socket.url.searchParams.get('terminal_id')).toBe('terminal');
  expect(connection.state().kind).toBe('connecting');
  expect(socket.send).not.toHaveBeenCalled();

  socket.open();
  expect(socket.send).toHaveBeenCalledWith(JSON.stringify({ type: 'resize', cols: 100, rows: 30 }));
  const input = new TextEncoder().encode('echo ready');
  connection.write(input);
  expect(socket.send).toHaveBeenCalledTimes(1);

  socket.receive(JSON.stringify({ type: 'ready' }));
  expect(connection.state().kind).toBe('connected');
  expect(socket.send).toHaveBeenLastCalledWith(input);
});

it('applies the shared size before its output without proposing it back', async () => {
  vi.useFakeTimers();
  const events: (number | { cols: number; rows: number })[] = [];
  const { connection, dispose } = setup({
    applySize: (size) => events.push(size),
    output: (bytes) => events.push(bytes.byteLength),
  });
  try {
    connection.connect();
    await vi.advanceTimersByTimeAsync(0);
    const socket = connectReady();
    socket.receive(new ArrayBuffer(8));
    socket.receive(JSON.stringify({ type: 'size', cols: 60, rows: 24 }));
    socket.receive(new ArrayBuffer(12));
    connection.resize();
    expect(events).toEqual([{ cols: 100, rows: 30 }, 8, { cols: 60, rows: 24 }, 12]);
    expect(socket.send.mock.calls).toEqual([[JSON.stringify({ type: 'resize', cols: 100, rows: 30 })]]);
  } finally {
    dispose();
  }
});

it('rejects output before the shared size of a fresh attachment', async () => {
  vi.useFakeTimers();
  const { connection, consumed, dispose } = setup();
  try {
    connection.connect();
    await vi.advanceTimersByTimeAsync(0);
    const socket = Socket.instances[0];
    socket.open();
    socket.receive(JSON.stringify({ type: 'ready' }));
    socket.receive(new ArrayBuffer(8));
    expect(connection.state().kind).toBe('error');
    expect(consumed).toEqual([]);
  } finally {
    dispose();
  }
});

it('acknowledges consumed output only on the connection that produced it', async () => {
  vi.useFakeTimers();
  const { connection, consumed, dispose } = setup();
  try {
    connection.connect();
    await vi.advanceTimersByTimeAsync(0);
    const first = connectReady();
    first.receive(new ArrayBuffer(8192));
    expect(first.send).not.toHaveBeenCalledWith(JSON.stringify({ type: 'ack', bytes: 8192 }));
    consumed[0]();
    expect(first.send).toHaveBeenCalledWith(JSON.stringify({ type: 'ack', bytes: 8192 }));

    first.receive(new ArrayBuffer(200));
    connection.disconnect();
    connection.connect();
    await vi.advanceTimersByTimeAsync(0);
    const second = connectReady();
    consumed[1]();
    expect(first.send).not.toHaveBeenCalledWith(JSON.stringify({ type: 'ack', bytes: 200 }));
    expect(second.send).not.toHaveBeenCalledWith(JSON.stringify({ type: 'ack', bytes: 200 }));
  } finally {
    dispose();
  }
});

it('resets the retry budget after ready and stops after three failed reattaches', async () => {
  vi.useFakeTimers();
  const { connection, dispose } = setup();
  try {
    connection.connect();
    await vi.advanceTimersByTimeAsync(0);
    const initial = connectReady();
    initial.serverClose();
    await vi.advanceTimersByTimeAsync(500);
    const recovered = connectReady();
    recovered.serverClose();
    await vi.advanceTimersByTimeAsync(500);
    expect(Socket.instances.length).toBe(3); // ready grants a fresh retry budget

    const first = Socket.instances[2];
    first.open();
    first.serverClose();
    await vi.advanceTimersByTimeAsync(1000);
    const second = Socket.instances[3];
    second.open();
    second.serverClose();
    await vi.advanceTimersByTimeAsync(2000);
    const last = Socket.instances[4];
    last.open();
    last.serverClose();
    await vi.advanceTimersByTimeAsync(10000);
    expect(Socket.instances).toHaveLength(5);
    expect(connection.state().kind).toBe('error');
  } finally {
    dispose();
  }
});

it('cancels retries while hidden and only recovers an active error on online', async () => {
  vi.useFakeTimers();
  const { connection, listeners, dispose } = setup();
  try {
    connection.connect();
    await vi.advanceTimersByTimeAsync(0);
    const socket = Socket.instances[0];
    socket.open();
    socket.receive(JSON.stringify({ type: 'ready' }));
    socket.serverClose();
    expect(connection.state().kind).toBe('connecting');
    connection.disconnect();
    expect(connection.state().kind).toBe('disconnected');
    await vi.advanceTimersByTimeAsync(5000);
    expect(Socket.instances).toHaveLength(1);
    listeners.get('online')?.();
    expect(Socket.instances).toHaveLength(1);

    connection.connect();
    await vi.advanceTimersByTimeAsync(0);
    const failed = Socket.instances[1];
    failed.open();
    failed.receive('invalid terminal event');
    expect(connection.state().kind).toBe('error');
    listeners.get('online')?.();
    await vi.advanceTimersByTimeAsync(0);
    expect(Socket.instances).toHaveLength(3);
  } finally {
    dispose();
  }
});
