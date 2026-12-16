import { createSignal } from 'solid-js';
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
  private resourceAccess = false;
  private readonly connection = createSignal<number>();
  identity() {
    return this.connection[0]();
  }
  hostResources() {
    return this.identity() !== undefined && this.resourceAccess;
  }
  terminalError: RpcError | null = null;
  private socket: WebSocket | null = null;
  private serial = 0;
  private generation = 0;
  private pending = new Map<string, Pending>();
  private readonly notifications = new Set<(method: string, params: unknown) => void>();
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
            if (message.method === 'observation/closed') {
              this.terminalError = new RpcError(
                '观察已终止：' +
                  message.params.kind +
                  (message.params.message ? ' — ' + message.params.message : ''),
                message.params.kind,
              );
              continue;
            }
            if (typeof message.method === 'string' && message.id === undefined) {
              for (const notify of this.notifications) notify(message.method, message.params);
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
      host_resources?: boolean;
    }>('initialize', {
      protocol_version: 23,
    });
    if (generation !== this.generation) throw new RpcError('连接已替换');
    if (initialized.protocol_version !== 23 || !initialized.instance_id) {
      this.disconnect();
      throw new RpcError('服务协议不匹配，请刷新页面', 'Conflict');
    }
    this.instanceId = initialized.instance_id;
    this.resourceAccess = initialized.host_resources === true;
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
              reject(new RpcError('响应超时，请查询实际状态', 'OutcomeUnknown'));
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
  listenNotifications(notify: (method: string, params: unknown) => void) {
    this.notifications.add(notify);
    return () => {
      this.notifications.delete(notify);
    };
  }
  disconnect() {
    this.generation++;
    this.resourceAccess = false;
    this.connection[1](undefined);
    const socket = this.socket;
    this.socket = null;
    socket?.close();
    this.failPending();
  }
  disconnectForRecovery() {
    if (!this.socket) return;
    this.disconnect();
    this.onDisconnect();
  }
  private failPending() {
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer);
      pending.reject(new RpcError('连接已断开；操作结果可能已经提交', 'OutcomeUnknown'));
    }
    this.pending.clear();
  }
}
