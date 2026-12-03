import { createSignal } from 'solid-js';
import type { Change, Scope } from './protocol';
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
/** One socket, no business retries. A new connection re-registers scopes and reads current facts. */
export class RpcClient {
  instanceId = '';
  private readonly connection = createSignal<number>();
  identity() {
    return this.connection[0]();
  }
  terminalError: RpcError | null = null;
  private socket: WebSocket | null = null;
  private serial = 0;
  private generation = 0;
  private pending = new Map<string, Pending>();
  private subscriptionIntent = new Map<string, (event: Change) => void>();
  private subscriptions = new Map<string, (event: Change) => void>();
  private subscriptionOps = new Map<string, Promise<void>>();
  onDisconnect = () => {};
  get connected() {
    return this.socket?.readyState === WebSocket.OPEN;
  }
  async connect() {
    this.disconnect();
    this.terminalError = null;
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
        if (generation === this.generation) this.disconnectForRecovery();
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
              this.subscriptions.get(JSON.stringify(message.params.scope))?.(message.params.event);
              continue;
            }
            if (message.method === 'observation/closed') {
              this.terminalError = new RpcError(
                '观察已终止：' +
                  message.params.kind +
                  (message.params.message ? ' — ' + message.params.message : ''),
                message.params.kind,
              );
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
    const initialized = await this.call<{
      instance_id: string;
      protocol_version: number;
    }>('initialize', {
      protocol_version: 21,
    });
    if (initialized.protocol_version !== 21 || !initialized.instance_id) {
      this.disconnect();
      throw new RpcError('服务协议不匹配，请刷新页面', 'Conflict');
    }
    this.instanceId = initialized.instance_id;
    this.connection[1](generation);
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
  private serializeSubscription(key: string, operation: () => Promise<void>) {
    const generation = this.generation;
    const previous = this.subscriptionOps.get(key);
    const guarded = () => {
      if (this.generation !== generation) throw new RpcError('连接已替换');
      return operation();
    };
    const pending = previous ? previous.catch(() => {}).then(guarded) : guarded();
    this.subscriptionOps.set(key, pending);
    void pending
      .finally(() => {
        if (this.subscriptionOps.get(key) === pending) this.subscriptionOps.delete(key);
      })
      .catch(() => {});
    return pending;
  }
  async subscribe(scope: Scope, change: (event: Change) => void) {
    const key = JSON.stringify(scope);
    this.subscriptionIntent.set(key, change);
    try {
      await this.serializeSubscription(key, async () => {
        if (this.subscriptionIntent.get(key) !== change) return;
        this.subscriptions.set(key, change);
        await this.call<null>('subscription/subscribe', { scope });
      });
    } catch (error) {
      if (this.subscriptionIntent.get(key) === change) this.subscriptionIntent.delete(key);
      if (this.subscriptions.get(key) === change) this.subscriptions.delete(key);
      throw error;
    }
  }
  async unsubscribe(scope: Scope) {
    const key = JSON.stringify(scope);
    this.subscriptionIntent.delete(key);
    this.subscriptions.delete(key);
    await this.serializeSubscription(key, async () => {
      this.subscriptions.delete(key);
      await this.call<null>('subscription/unsubscribe', { scope });
    });
  }
  disconnect() {
    this.generation++;
    this.connection[1](undefined);
    const socket = this.socket;
    this.socket = null;
    socket?.close();
    this.failPending();
    this.subscriptionIntent.clear();
    this.subscriptions.clear();
    this.subscriptionOps.clear();
  }
  disconnectForRecovery() {
    if (!this.socket) return;
    this.disconnect();
    this.onDisconnect();
  }
  private failPending() {
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer);
      pending.reject(new RpcError('连接已断开；操作结果可能已经提交'));
    }
    this.pending.clear();
  }
}
