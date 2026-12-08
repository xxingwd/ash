import { createSignal, onCleanup } from 'solid-js';

type State =
  | { kind: 'disconnected' }
  | { kind: 'connecting' }
  | { kind: 'connected' }
  | { kind: 'error'; message: string };
type Size = { cols: number; rows: number };
type Event =
  | { type: 'ready' }
  | ({ type: 'size' } & Size)
  | { type: 'detached' }
  | { type: 'error'; message: string };

const MAX_RETRIES = 3;
const INPUT_LIMIT = 64 * 1024;
const CONNECT_TIMEOUT = 10_000;

function parseEvent(raw: string): Event {
  const value: unknown = JSON.parse(raw);
  if (value && typeof value === 'object' && 'type' in value) {
    switch (value.type) {
      case 'ready':
      case 'detached':
        return { type: value.type };
      case 'size': {
        const { cols, rows } = value as Partial<Size>;
        if (
          typeof cols === 'number' &&
          Number.isInteger(cols) &&
          cols >= 2 &&
          cols <= 500 &&
          typeof rows === 'number' &&
          Number.isInteger(rows) &&
          rows >= 1 &&
          rows <= 200
        )
          return { type: 'size', cols, rows };
        break;
      }
      case 'error':
        if ('message' in value && typeof value.message === 'string')
          return { type: 'error', message: value.message };
    }
  }
  throw new Error('终端返回了无法识别的消息');
}

/** One visible project terminal owns one attachment; retry only attaches, never creates a Shell. */
export function createTerminalConnection(options: {
  identity: { project_id: string; terminal_id: string };
  initialize: () => Promise<void>;
  proposedSize: () => Size | undefined;
  applySize: (size: Size) => void;
  output: (bytes: Uint8Array, consumed: () => void) => void;
  connecting: () => void;
  ready: () => void;
  detached: () => void;
}) {
  const [state, setState] = createSignal<State>({ kind: 'disconnected' });
  let socket: WebSocket | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let version = 0;
  let active = false;
  let retries = 0;
  let sentSize: string | undefined;
  let queued: Uint8Array<ArrayBuffer>[] = [];
  let queuedBytes = 0;

  function clearTimer() {
    clearTimeout(timer);
    timer = undefined;
  }
  function clearInput() {
    queued = [];
    queuedBytes = 0;
  }
  function release() {
    version++;
    clearTimer();
    const previous = socket;
    socket = undefined;
    sentSize = undefined;
    previous?.close();
  }
  function disconnect() {
    active = false;
    release();
    clearInput();
    setState({ kind: 'disconnected' });
  }
  function fail(message: string, retry: boolean) {
    release();
    options.detached();
    if (retry && active && retries < MAX_RETRIES) {
      setState({ kind: 'connecting' });
      timer = setTimeout(() => void attach(), 500 * 2 ** retries++);
    } else {
      clearInput();
      setState({ kind: 'error', message });
    }
  }
  function sendInput(bytes: Uint8Array<ArrayBuffer>) {
    if (socket?.readyState !== WebSocket.OPEN) return;
    for (let offset = 0; offset < bytes.length; offset += 16384)
      socket.send(bytes.subarray(offset, offset + 16384));
  }
  function sendQueuedInput() {
    const pending = queued;
    clearInput();
    for (const bytes of pending) sendInput(bytes);
  }
  function write(bytes: Uint8Array<ArrayBuffer>) {
    if (!active) return;
    if (state().kind === 'connected') sendInput(bytes);
    else if (state().kind === 'connecting' && queuedBytes + bytes.length <= INPUT_LIMIT) {
      queued.push(bytes.slice());
      queuedBytes += bytes.length;
    }
  }
  function resize() {
    if (socket?.readyState !== WebSocket.OPEN) return;
    const size = options.proposedSize();
    if (!size) return;
    const next = JSON.stringify({ type: 'resize', cols: size.cols, rows: size.rows });
    if (next === sentSize) return;
    sentSize = next;
    socket.send(next);
  }
  async function attach() {
    release();
    const attempt = version;
    setState({ kind: 'connecting' });
    options.connecting();
    try {
      await options.initialize();
      if (!active || attempt !== version) return;
      const url = new URL('/api/workspace/terminal', location.href);
      url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
      url.search = new URLSearchParams(options.identity).toString();
      const connection = new WebSocket(url);
      socket = connection;
      let hasSize = false;
      connection.binaryType = 'arraybuffer';
      timer = setTimeout(() => fail('连接终端超时，请重试。', true), CONNECT_TIMEOUT);
      connection.onopen = () => {
        if (socket === connection) resize();
      };
      connection.onmessage = (event) => {
        if (socket !== connection) return;
        if (event.data instanceof ArrayBuffer) {
          if (!hasSize) {
            fail('终端未提供画面尺寸', false);
            return;
          }
          const bytes = new Uint8Array(event.data);
          options.output(bytes, () => {
            // A previous xterm write may finish after disconnect or reconnect.
            if (socket === connection && connection.readyState === WebSocket.OPEN)
              connection.send(JSON.stringify({ type: 'ack', bytes: bytes.byteLength }));
          });
          return;
        }
        try {
          const message = parseEvent(event.data);
          switch (message.type) {
            case 'ready':
              clearTimer();
              retries = 0;
              setState({ kind: 'connected' });
              sendQueuedInput();
              options.ready();
              break;
            case 'size':
              if (state().kind !== 'connected') throw new Error('终端尚未就绪');
              hasSize = true;
              options.applySize({ cols: message.cols, rows: message.rows });
              break;
            case 'detached':
              fail('终端客户端已分离，请重新连接。', false);
              break;
            case 'error':
              fail(message.message, false);
              break;
          }
        } catch {
          fail('终端返回了无法识别的消息', false);
        }
      };
      connection.onerror = () => {
        if (socket === connection) fail('无法连接终端，请检查服务后重试。', true);
      };
      connection.onclose = () => {
        if (socket === connection) fail('终端连接已断开，请重试。', true);
      };
    } catch (cause) {
      if (!active || attempt !== version) return;
      fail(cause instanceof Error ? cause.message : String(cause), false);
    }
  }
  function connect() {
    if (active && (state().kind === 'connected' || state().kind === 'connecting')) return;
    active = true;
    retries = 0;
    clearInput();
    void attach();
  }
  function recover() {
    if (active && state().kind !== 'connected' && !socket) {
      retries = 0;
      void attach();
    }
  }
  window.addEventListener('online', recover);
  onCleanup(() => {
    window.removeEventListener('online', recover);
    disconnect();
  });
  return { state, connect, disconnect, resize, write };
}
