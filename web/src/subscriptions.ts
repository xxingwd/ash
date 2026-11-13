import { createSignal } from 'solid-js';
import { rpc, type RpcClient } from './rpc';
import type { Change, Scope, Snapshot, ReadPage, HistoryPosition, ProcessPosition } from './protocol';
import { RpcError } from './rpc';
import { historyBatchSize } from './pane-state';

type Observation = { scope: Scope; users: number; id?: string; pending?: Promise<void> };
/** The controller and bound panels share scopes and restore the same desired observations. */
export class Subscriptions {
  private readonly desired = new Map<string, Observation>();
  private generation = 0;
  private serial = 0;
  private requests = new Map<
    string,
    {
      sessionId: string;
      requestId: string;
      generation: number;
      timer: ReturnType<typeof setTimeout>;
      resolve: (page: ReadPage) => void;
      reject: (error: Error) => void;
      promise: Promise<ReadPage>;
    }
  >();
  private readonly status = createSignal(0);
  private publish() {
    this.status[1]((version) => version + 1);
  }
  isReady(scope: Scope) {
    this.status[0]();
    return !!this.desired.get(JSON.stringify(scope))?.id;
  }
  released: (sessionId: string) => void = () => {};
  install: (snapshot: Snapshot) => void = () => {};
  change: (event: Change) => void = () => {};
  page: (sessionId: string, page: ReadPage) => void = () => {};
  constructor(private readonly client: RpcClient) {}
  retain(scope: Scope) {
    const key = JSON.stringify(scope);
    let observation = this.desired.get(key);
    if (!observation) {
      observation = { scope, users: 0 };
      this.desired.set(key, observation);
    }
    observation.users++;
    const current = observation;
    let released = false;
    const ensure = () => this.ensure(key, current);
    return {
      get ready() {
        return released ? Promise.resolve() : ensure();
      },
      release: () => {
        if (released) return;
        released = true;
        if (--current.users) return;
        if (this.desired.get(key) === current) this.desired.delete(key);
        if (current.scope.kind === 'session') {
          this.cancelReads(current.scope.session_id);
          this.released(current.scope.session_id);
        }
        this.publish();
        if (current.id && this.client.connected) void this.client.unsubscribe(current.id).catch(() => {});
      },
    };
  }
  forgetSession(id: string) {
    const key = JSON.stringify({ kind: 'session', session_id: id });
    const observation = this.desired.get(key);
    this.desired.delete(key);
    this.cancelReads(id);
    this.released(id);
    this.publish();
    if (observation?.id && this.client.connected)
      void this.client.unsubscribe(observation.id).catch(() => {});
  }
  private cancelReads(sessionId: string) {
    for (const [key, request] of this.requests)
      if (request.sessionId === sessionId) {
        this.requests.delete(key);
        clearTimeout(request.timer);
        request.reject(new RpcError('会话观察已释放'));
      }
  }
  reset() {
    this.generation++;
    for (const request of this.requests.values()) {
      clearTimeout(request.timer);
      request.reject(new RpcError('观察已变化'));
    }
    this.requests.clear();
    for (const observation of this.desired.values()) {
      observation.id = undefined;
      observation.pending = undefined;
      if (observation.scope.kind === 'session') this.released(observation.scope.session_id);
    }
    this.publish();
  }
  identity(sessionId: string) {
    this.status[0]();
    const id = this.desired.get(JSON.stringify({ kind: 'session', session_id: sessionId }))?.id;
    return id ? `${this.generation}/${id}` : undefined;
  }
  history(sessionId: string, branchId: string, position: HistoryPosition, limit = historyBatchSize) {
    return this.read(sessionId, 'session/history', { branch_id: branchId, position, limit });
  }
  queue(sessionId: string, branchId: string, after: string | null) {
    return this.read(sessionId, 'session/queue', { branch_id: branchId, after });
  }
  communications(sessionId: string, before: string | null) {
    return this.read(sessionId, 'session/communications', { before });
  }
  detail(sessionId: string, targetSession: string, messageId: string) {
    return this.read(sessionId, 'session/detail', { session_id: targetSession, message_id: messageId });
  }
  process(sessionId: string, targetSession: string, messageId: string, position: ProcessPosition) {
    return this.read(sessionId, 'session/process', {
      session_id: targetSession,
      message_id: messageId,
      position,
    });
  }
  async releaseRange(sessionId: string, rangeId: string) {
    const observation = this.desired.get(JSON.stringify({ kind: 'session', session_id: sessionId }));
    const id = observation?.id;
    for (let attempt = 0; attempt < 2 && id && this.client.connected && observation?.id === id; attempt++) {
      try {
        await this.client.call('subscription/releaseRange', { subscription_id: id, range_id: rangeId });
        return;
      } catch (error) {
        if (attempt === 1 && this.client.connected && observation?.id === id) throw error;
      }
    }
  }
  private async read(sessionId: string, method: string, params: object): Promise<ReadPage> {
    const scope: Scope = { kind: 'session', session_id: sessionId };
    const observation = this.desired.get(JSON.stringify(scope));
    if (!observation) throw new RpcError('会话观察尚未建立');
    await this.ensure(JSON.stringify(scope), observation);
    if (!observation.id) throw new RpcError('会话观察尚未就绪');
    const key = `${this.generation}/${sessionId}/${method}/${JSON.stringify(params)}`;
    const old = this.requests.get(key);
    if (old) return old.promise;
    if (this.requests.size >= 64) throw new RpcError('读取请求过多', 'Overloaded');
    let resolve!: (page: ReadPage) => void, reject!: (error: Error) => void;
    const promise = new Promise<ReadPage>((yes, no) => {
      resolve = yes;
      reject = no;
    });
    const request = {
      sessionId,
      requestId: String(++this.serial),
      generation: this.generation,
      resolve,
      reject,
      promise,
      timer: setTimeout(() => {
        if (this.requests.get(key) !== request) return;
        this.requests.delete(key);
        reject(new RpcError('读取页面超时，正在重新建立观察'));
        this.client.disconnect();
      }, 120000),
    };
    this.requests.set(key, request);
    void this.client
      .call(method, { ...params, subscription_id: observation.id, request_id: request.requestId })
      .catch((error) => {
        if (this.requests.get(key) === request) {
          this.requests.delete(key);
          clearTimeout(request.timer);
          reject(error);
        }
      });
    return promise;
  }
  private receivePage(sessionId: string, requestId: string, page: ReadPage) {
    const found = [...this.requests].find(
      ([, request]) =>
        request.generation === this.generation &&
        request.sessionId === sessionId &&
        request.requestId === requestId,
    );
    if (!found) return;
    const [key, request] = found;
    this.requests.delete(key);
    clearTimeout(request.timer);
    if (page.kind === 'error') request.reject(new RpcError(page.error.message, page.error.kind));
    else {
      this.page(sessionId, page);
      request.resolve(page);
    }
  }
  async restore() {
    const ordered = [...this.desired].sort(
      (a, b) => Number(a[1].scope.kind === 'session') - Number(b[1].scope.kind === 'session'),
    );
    for (const [key, observation] of ordered)
      if (this.desired.get(key) === observation) await this.ensure(key, observation);
  }
  private ensure(key: string, observation: Observation): Promise<void> {
    if (!this.client.connected || this.desired.get(key) !== observation || observation.id)
      return Promise.resolve();
    if (observation.pending) return observation.pending;
    const generation = this.generation;
    const valid = () => generation === this.generation && this.desired.get(key) === observation;
    observation.pending = this.client
      .subscribe(
        observation.scope,
        (snapshot) => {
          if (valid()) this.install(snapshot);
        },
        (event) => {
          if (valid()) this.change(event);
        },
        (requestId, page) => {
          if (valid() && observation.scope.kind === 'session')
            this.receivePage(observation.scope.session_id, requestId, page);
        },
      )
      .then((id) => {
        if (valid()) {
          observation.id = id;
          this.publish();
        } else if (generation === this.generation && this.client.connected)
          void this.client.unsubscribe(id).catch(() => {});
      })
      .finally(() => {
        if (valid()) observation.pending = undefined;
      });
    return observation.pending;
  }
}
export const subscriptions = new Subscriptions(rpc);
