import { createSignal } from 'solid-js';
import { rpc, RpcError, type RpcClient } from './rpc';
import type {
  Change,
  Scope,
  Snapshot,
  Project,
  ReadPage,
  HistoryPosition,
  ItemPosition,
  ItemGroup,
  DebugTurnsParams,
  DebugItemsParams,
  DebugItemDetailParams,
  HistoryParams,
  QueueParams,
  TimelineParams,
  GroupItemsParams,
  ItemDetailParams,
} from './protocol';
import { historyBatchSize } from './pane-state';

type ReadParams = {
  'session/debugTurns': DebugTurnsParams;
  'session/debugItems': DebugItemsParams;
  'session/debugItemDetail': DebugItemDetailParams;
  'session/history': HistoryParams;
  'session/queue': QueueParams;
  'session/timeline': TimelineParams;
  'session/groupItems': GroupItemsParams;
  'session/itemDetail': ItemDetailParams;
};
type ReadMethod = keyof ReadParams;
type ReadArgs<M extends ReadMethod> = Omit<ReadParams[M], 'subscription_id' | 'request_id'>;
type SuccessPage = Exclude<ReadPage, { kind: 'error' }>;
const pageKinds = {
  'session/debugTurns': 'debug_turns',
  'session/debugItems': 'debug_items',
  'session/debugItemDetail': 'debug_item_detail',
  'session/history': 'history',
  'session/queue': 'queue',
  'session/timeline': 'timeline',
  'session/groupItems': 'items',
  'session/itemDetail': 'item_detail',
} as const satisfies Record<ReadMethod, SuccessPage['kind']>;
type ResponsePage<M extends ReadMethod> = Extract<SuccessPage, { kind: (typeof pageKinds)[M] }>;

// A Debug item page shares the range shape but never owns a server lease.
function leasedRange(page: SuccessPage) {
  switch (page.kind) {
    case 'history':
    case 'timeline':
    case 'items':
      return page.page.range.range_id;
    case 'queue':
    case 'item_detail':
      return page.range_id;
  }
}

type Observation = {
  scope: Scope;
  users: number;
  id?: string;
  pending?: Promise<void>;
  failure?: Error;
  projects?: Project[];
};
type DetailLease = {
  readonly key: string;
  readonly observed: string;
  readonly sessionId: string;
  readonly itemId: string;
  users: number;
  range?: string;
  pending?: Promise<void>;
};
/** The controller and bound panels share scopes and restore the same desired observations. */
export class Subscriptions {
  private readonly desired = new Map<string, Observation>();
  private generation = 0;
  private readonly rangeReleases = new Map<Observation, Set<Promise<void>>>();
  private serial = 0;
  private readonly detailLeases = new Map<string, DetailLease>();
  detailReleased: (rangeId: string) => void = () => {};
  private requests = new Map<
    string,
    {
      sessionId: string;
      requestId: string;
      generation: number;
      timer: ReturnType<typeof setTimeout>;
      resolve: (page: SuccessPage) => void;
      reject: (error: Error) => void;
      promise: Promise<SuccessPage>;
      kind: SuccessPage['kind'];
      branchId?: string;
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
  sessionFailure(sessionId: string) {
    this.status[0]();
    const key = JSON.stringify({ kind: 'session', session_id: sessionId });
    return this.desired.get(key)?.failure;
  }
  retrySession(sessionId: string) {
    const key = JSON.stringify({ kind: 'session', session_id: sessionId });
    const observation = this.desired.get(key);
    if (!this.client.connected || !observation?.failure) return;
    observation.failure = undefined;
    void this.ensure(key, observation).catch(() => {}); // The current observation owns the failure.
    this.publish();
  }
  released: (sessionId: string, cache: boolean) => void = () => {};
  ready: (sessionId: string) => void = () => {};
  interrupted: (sessionId: string) => void = () => {};
  install: (snapshot: Snapshot) => void = () => {};
  change: (event: Change) => void = () => {};
  page: (sessionId: string, page: ReadPage, branchId?: string) => void = () => {};
  selectedBranch: (sessionId: string) => string | undefined = () => undefined;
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
      get projects() {
        return current.projects;
      },
      release: () => {
        if (released) return;
        released = true;
        if (--current.users === 0) this.retire(key, current);
      },
    };
  }
  forgetSession(id: string) {
    const key = JSON.stringify({ kind: 'session', session_id: id });
    const observation = this.desired.get(key);
    if (observation) this.retire(key, observation);
  }
  private retire(key: string, observation: Observation) {
    if (this.desired.get(key) !== observation) return;
    this.desired.delete(key);
    if (observation.scope.kind === 'session') {
      this.cancelReads(observation.scope.session_id);
      this.released(observation.scope.session_id, true);
    }
    this.publish();
    if (observation.id && this.client.connected) void this.client.unsubscribe(observation.id).catch(() => {});
  }
  private cancelReads(sessionId: string) {
    for (const [key, request] of this.requests)
      if (request.sessionId === sessionId) {
        this.requests.delete(key);
        clearTimeout(request.timer);
        request.reject(new RpcError('会话观察已释放'));
      }
  }
  reset(reason: 'disconnect' | 'dispose' = 'disconnect') {
    this.generation++;
    for (const request of this.requests.values()) {
      clearTimeout(request.timer);
      request.reject(new RpcError('观察已变化'));
    }
    this.requests.clear();
    this.rangeReleases.clear();
    for (const lease of this.detailLeases.values()) {
      if (lease.range) this.detailReleased(lease.range);
      lease.range = undefined;
      lease.pending = undefined;
    }
    for (const observation of this.desired.values()) {
      observation.id = undefined;
      observation.pending = undefined;
      observation.failure = undefined;
      observation.projects = undefined;
      if (observation.scope.kind === 'session') {
        const id = observation.scope.session_id;
        if (reason === 'disconnect') this.interrupted(id);
        else this.released(id, false);
      }
    }
    this.publish();
  }
  identity(sessionId: string) {
    this.status[0]();
    const id = this.desired.get(JSON.stringify({ kind: 'session', session_id: sessionId }))?.id;
    return id ? `${this.generation}/${id}` : undefined;
  }
  debugTurns(sessionId: string, branchId: string | null, before: string | null) {
    return this.read(sessionId, 'session/debugTurns', { session_id: sessionId, branch_id: branchId, before });
  }
  debugItems(sessionId: string, branchId: string | null, turnId: string, position: ItemPosition) {
    return this.read(sessionId, 'session/debugItems', {
      session_id: sessionId,
      branch_id: branchId,
      turn_id: turnId,
      position,
    });
  }
  debugItemDetail(sessionId: string, branchId: string | null, itemId: string) {
    return this.read(sessionId, 'session/debugItemDetail', {
      session_id: sessionId,
      branch_id: branchId,
      item_id: itemId,
    });
  }
  history(sessionId: string, branchId: string, position: HistoryPosition, limit = historyBatchSize) {
    return this.read(sessionId, 'session/history', { branch_id: branchId, position, limit });
  }
  queue(sessionId: string, branchId: string, after: string | null) {
    return this.read(sessionId, 'session/queue', { branch_id: branchId, after });
  }
  retainDetail(observed: string, sessionId: string, itemId: string) {
    const key = JSON.stringify([observed, sessionId, itemId]);
    let lease = this.detailLeases.get(key);
    if (!lease) {
      lease = { key, observed, sessionId, itemId, users: 0 };
      this.detailLeases.set(key, lease);
    }
    const current = lease;
    current.users++;
    let released = false;
    return {
      load: () => (released ? Promise.resolve() : this.loadDetail(current)),
      release: () => {
        if (released) return;
        released = true;
        if (--current.users || current.pending) return;
        this.dropDetail(current);
      },
    };
  }
  private dropDetail(lease: DetailLease) {
    if (this.detailLeases.get(lease.key) !== lease) return;
    this.detailLeases.delete(lease.key);
    if (lease.range) {
      this.releaseDetailRange(lease.observed, lease.range);
      lease.range = undefined;
    }
  }
  private releaseDetailRange(observed: string, range: string) {
    this.detailReleased(range);
    void this.releaseRange(observed, range).catch(() => {});
  }
  refreshDetail(observed: string, sessionId: string, itemId: string) {
    const lease = this.detailLeases.get(JSON.stringify([observed, sessionId, itemId]));
    return lease ? this.loadDetail(lease, true) : Promise.resolve();
  }
  private loadDetail(lease: DetailLease, refresh = false) {
    if (lease.pending) return lease.pending;
    if (lease.range && !refresh) return Promise.resolve();
    const pending = this.read(lease.observed, 'session/itemDetail', {
      session_id: lease.sessionId,
      item_id: lease.itemId,
    })
      .then((page) => {
        if (this.detailLeases.get(lease.key) !== lease) {
          this.releaseDetailRange(lease.observed, page.range_id);
          return;
        }
        if (lease.range && lease.range !== page.range_id)
          this.releaseDetailRange(lease.observed, lease.range);
        lease.range = page.range_id;
      })
      .finally(() => {
        if (lease.pending === pending) {
          lease.pending = undefined;
          if (!lease.users) this.dropDetail(lease);
        }
      });
    lease.pending = pending;
    return pending;
  }
  timeline(sessionId: string, targetSession: string, turnId: string, position: ItemPosition) {
    const branch = this.selectedBranch(targetSession);
    if (!branch) return Promise.reject(new RpcError('目标分支不可用'));
    return this.read(
      sessionId,
      'session/timeline',
      { session_id: targetSession, turn_id: turnId, position },
      branch,
    );
  }
  groupItems(
    sessionId: string,
    targetSession: string,
    turnId: string,
    group: ItemGroup,
    position: ItemPosition,
  ) {
    const branch = this.selectedBranch(targetSession);
    if (!branch) return Promise.reject(new RpcError('目标分支不可用'));
    return this.read(
      sessionId,
      'session/groupItems',
      { session_id: targetSession, turn_id: turnId, group, position },
      branch,
    );
  }
  releaseRange(sessionId: string, rangeId: string): Promise<void> {
    const observation = this.desired.get(JSON.stringify({ kind: 'session', session_id: sessionId }));
    const id = observation?.id;
    if (!observation || !id || !this.client.connected) return Promise.resolve();
    const generation = this.generation;
    const current = () =>
      generation === this.generation &&
      this.client.connected &&
      observation.id === id &&
      this.desired.get(JSON.stringify(observation.scope)) === observation;
    const release = async () => {
      for (let attempt = 0; attempt < 2 && current(); attempt++) {
        try {
          await this.client.call('subscription/releaseRange', { subscription_id: id, range_id: rangeId });
          return;
        } catch (error) {
          if (!current()) return;
          if (attempt === 1) {
            // Recreate the observation rather than allocate against unreleased leases.
            this.client.disconnectForRecovery();
            throw error;
          }
        }
      }
    };
    const promise = release();
    let pending = this.rangeReleases.get(observation);
    if (!pending) this.rangeReleases.set(observation, (pending = new Set()));
    pending.add(promise);
    const clear = () => {
      pending.delete(promise);
      if (!pending.size && this.rangeReleases.get(observation) === pending)
        this.rangeReleases.delete(observation);
    };
    void promise.then(clear, clear);
    return promise;
  }
  private read<M extends ReadMethod>(
    sessionId: string,
    method: M,
    params: ReadArgs<NoInfer<M>>,
    branchId?: string,
  ): Promise<ResponsePage<M>>;
  private async read(
    sessionId: string,
    method: ReadMethod,
    params: { [M in ReadMethod]: ReadArgs<M> }[ReadMethod],
    branchId?: string,
  ): Promise<SuccessPage> {
    const scope: Scope = { kind: 'session', session_id: sessionId };
    const scopeKey = JSON.stringify(scope);
    const observation = this.desired.get(scopeKey);
    if (!observation) throw new RpcError('会话观察尚未建立');
    const generation = this.generation;
    const current = () => generation === this.generation && this.desired.get(scopeKey) === observation;
    await this.ensure(scopeKey, observation);
    if (!current()) throw new RpcError('观察已变化');
    const identity = observation.id;
    if (!identity) throw new RpcError('会话观察尚未就绪');
    const pending = this.rangeReleases.get(observation);
    if (pending?.size) await Promise.all(pending);
    if (!current() || observation.id !== identity) throw new RpcError('观察已变化');
    if (branchId && 'session_id' in params && this.selectedBranch(params.session_id) !== branchId)
      throw new RpcError('分支已变化，请重新读取');
    const key = `${this.generation}/${sessionId}/${method}/${JSON.stringify(params)}/${branchId ?? ''}`;
    const old = this.requests.get(key);
    if (old) return old.promise;
    if (this.requests.size >= 64) throw new RpcError('读取请求过多', 'Overloaded');
    let resolve!: (page: SuccessPage) => void, reject!: (error: Error) => void;
    const promise = new Promise<SuccessPage>((yes, no) => {
      resolve = yes;
      reject = no;
    });
    const request = {
      sessionId,
      branchId,
      kind: pageKinds[method],
      requestId: String(++this.serial),
      generation: this.generation,
      resolve,
      reject,
      promise,
      timer: setTimeout(() => {
        if (this.requests.get(key) !== request) return;
        this.requests.delete(key);
        reject(new RpcError('读取页面超时，正在重新建立观察'));
        this.client.disconnectForRecovery();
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
    if (page.kind === 'error') {
      request.reject(new RpcError(page.error.message, page.error.kind));
      return;
    }
    const fail = (message: string) => {
      const range = leasedRange(page);
      if (range) void this.releaseRange(sessionId, range).catch(() => {});
      request.reject(new RpcError(message));
    };
    if (page.kind !== request.kind) {
      fail('读取响应类型错误');
      return;
    }
    const branch =
      page.kind === 'history'
        ? page.page.range.branch_id
        : page.kind === 'queue'
          ? page.page.branch_id
          : undefined;
    if (
      ((page.kind === 'items' || page.kind === 'timeline') &&
        (!request.branchId || this.selectedBranch(page.page.range.session_id) !== request.branchId)) ||
      (branch !== undefined && this.selectedBranch(sessionId) !== branch)
    ) {
      fail('分支已变化，请重新读取');
      return;
    }
    this.page(sessionId, page, request.branchId);
    request.resolve(page);
  }

  async restore(group: 'all' | 'projects' | 'sessions' = 'all', sessionMissing?: (id: string) => void) {
    const generation = this.generation;
    const ordered = [...this.desired].sort(
      (a, b) => Number(a[1].scope.kind === 'session') - Number(b[1].scope.kind === 'session'),
    );
    for (const [key, observation] of ordered) {
      if (generation !== this.generation) return;
      if (
        (group !== 'all' && (group === 'sessions') !== (observation.scope.kind === 'session')) ||
        this.desired.get(key) !== observation
      )
        continue;
      try {
        await this.ensure(key, observation);
      } catch (error) {
        if (generation !== this.generation || this.desired.get(key) !== observation) continue;
        if (observation.scope.kind !== 'session') throw error;
        if (error instanceof RpcError && error.kind === 'NotFound') {
          this.retire(key, observation);
          sessionMissing?.(observation.scope.session_id);
        }
        // A failed session baseline is retryable without restarting the shared connection.
      }
    }
    if (generation === this.generation && group !== 'projects')
      for (const lease of this.detailLeases.values())
        if (lease.users && this.identity(lease.observed)) await this.loadDetail(lease);
  }
  private ensure(key: string, observation: Observation): Promise<void> {
    if (!this.client.connected || this.desired.get(key) !== observation || observation.id)
      return Promise.resolve();
    if (observation.pending) return observation.pending;
    if (observation.failure) return Promise.reject(observation.failure);
    const generation = this.generation;
    const valid = () => generation === this.generation && this.desired.get(key) === observation;
    observation.pending = this.client
      .subscribe(
        observation.scope,
        (snapshot) => {
          if (valid()) {
            if (snapshot.scope.kind === 'session') observation.projects = snapshot.projects;
            this.install(snapshot);
          }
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
          if (observation.scope.kind === 'session') this.ready(observation.scope.session_id);
        } else if (generation === this.generation && this.client.connected)
          void this.client.unsubscribe(id).catch(() => {});
      })
      .catch((error: unknown) => {
        if (valid() && this.client.connected && observation.scope.kind === 'session')
          observation.failure = error instanceof Error ? error : new Error(String(error));
        throw error;
      })
      .finally(() => {
        if (!valid()) return;
        observation.pending = undefined;
        if (observation.failure) this.publish();
      });
    return observation.pending;
  }
}
export const subscriptions = new Subscriptions(rpc);
