import type { Change, Scope, Snapshot } from './protocol';
import { bandwidth } from './bandwidth';
export class RpcError extends Error {
  constructor(
    message: string,
    readonly kind = 'OutcomeUnknown',
    readonly code = -32000,
  ) {
    super(message);
  }
}
type Pending = {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  result?: (value: unknown) => void;
  timer?: ReturnType<typeof setTimeout>;
};
/** One socket, no business retries. A new connection must establish fresh snapshots. */
export class RpcClient {
  private socket: WebSocket | null = null;
  private serial = 0;
  private generation = 0;
  private pending = new Map<string, Pending>();
  private subscriptions = new Map<
    string,
    { change: (event: Change) => void; install: (snapshot: Snapshot) => void }
  >();
  onDisconnect = () => {};
  get connected() {
    return this.socket?.readyState === WebSocket.OPEN;
  }
  async connect() {
    this.disconnect();
    const generation = this.generation;
    const url = new URL('/rpc', location.href);
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const socket = new WebSocket(url);
    this.socket = socket;
    await new Promise<void>((resolve, reject) => {
      const timeout = setTimeout(() => {
        reject(new RpcError('连接超时'));
        socket.close();
      }, 10000);
      socket.onopen = () => {
        clearTimeout(timeout);
        resolve();
      };
      socket.onerror = () => {
        clearTimeout(timeout);
        reject(new RpcError('连接失败'));
      };
      socket.onclose = () => {
        clearTimeout(timeout);
        reject(new RpcError('连接已关闭'));
        if (generation !== this.generation) return;
        this.socket = null;
        this.failPending();
        this.subscriptions.clear();
        this.onDisconnect();
      };
      socket.onmessage = (event) => {
        if (generation !== this.generation || socket !== this.socket) return;
        try {
          if (typeof event.data !== 'string') throw new Error('响应类型错误');
          bandwidth.record('received', event.data);
          const messages: unknown = JSON.parse(event.data);
          for (const message of Array.isArray(messages) ? messages : [messages]) {
            if (message.jsonrpc !== '2.0') throw new Error('协议版本错误');
            if (message.method === 'event') {
              this.subscriptions.get(message.params.subscription_id)?.change(message.params.event);
              continue;
            }
            if (message.method === 'snapshot') {
              this.subscriptions.get(message.params.subscription_id)?.install(message.params.snapshot);
              continue;
            }
            const pending = this.pending.get(String(message.id));
            if (!pending) continue;
            this.pending.delete(String(message.id));
            clearTimeout(pending.timer);
            if (message.error)
              pending.reject(
                new RpcError(message.error.message, message.error.data?.kind, message.error.code),
              );
            else {
              try {
                pending.result?.(message.result);
                pending.resolve(message.result);
              } catch (error) {
                pending.reject(error instanceof Error ? error : new Error(String(error)));
                throw error;
              }
            }
          }
        } catch {
          socket.close();
        }
      };
    });
    if (generation !== this.generation) throw new RpcError('连接已替换');
    await this.call('initialize', { protocol_version: 2 });
  }
  call<T>(method: string, params: object = {}, result?: (value: T) => void): Promise<T> {
    if (!this.connected) return Promise.reject(new RpcError('连接尚未就绪'));
    const id = String(++this.serial);
    return new Promise<T>((resolve, reject) => {
      const timer =
        method === 'session/copy' || method === 'session/fork'
          ? undefined
          : setTimeout(() => {
              this.pending.delete(id);
              reject(new RpcError('响应超时，请查询实际状态'));
            }, 120000);
      this.pending.set(id, {
        resolve: (v) => resolve(v as T),
        reject,
        timer,
        result: result ? (v) => result(v as T) : undefined,
      });
      try {
        const text = JSON.stringify({ jsonrpc: '2.0', id, method, params });
        this.socket!.send(text);
        bandwidth.record('sent', text);
      } catch (error) {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(error);
      }
    });
  }
  async subscribe(scope: Scope, install: (snapshot: Snapshot) => void, change: (event: Change) => void) {
    const result = await this.call<{ subscription_id: string; snapshot: Snapshot }>(
      'subscription/subscribe',
      { scope },
      (value) => {
        install(value.snapshot);
        this.subscriptions.set(value.subscription_id, { change, install });
      },
    );
    return result.subscription_id;
  }
  async unsubscribe(id: string) {
    this.subscriptions.delete(id);
    await this.call('subscription/unsubscribe', { subscription_id: id });
  }
  disconnect() {
    this.generation++;
    const socket = this.socket;
    this.socket = null;
    socket?.close();
    this.failPending();
    this.subscriptions.clear();
  }
  private failPending() {
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer);
      pending.reject(new RpcError('连接已断开；操作结果可能已经提交'));
    }
    this.pending.clear();
  }
}
export const rpc = new RpcClient();
