import { describe, expect, it } from 'vite-plus/test';
import { Subscriptions } from './subscriptions';
import type { RpcClient } from './rpc';
import type { Change, Scope, Snapshot, ReadPage } from './protocol';
class Client {
  connected = false;
  calls: {
    scope: Scope;
    install: (s: Snapshot) => void;
    change: (c: Change) => void;
    page: (id: string, page: ReadPage) => void;
    id: string;
  }[] = [];
  reads: {
    method: string;
    params: { request_id: string };
    resolve: () => void;
    reject: (error: Error) => void;
  }[] = [];
  released: string[] = [];
  disconnects = 0;
  onDisconnect = () => {};
  disconnectForRecovery() {
    this.disconnects++;
    this.connected = false;
    this.onDisconnect();
  }
  async subscribe(
    scope: Scope,
    install: (s: Snapshot) => void,
    change: (c: Change) => void,
    page: (id: string, page: ReadPage) => void,
  ) {
    const id = String(this.calls.length + 1);
    this.calls.push({ scope, install, change, page, id });
    return id;
  }
  async unsubscribe(id: string) {
    this.released.push(id);
  }
  call(method: string, params: { request_id: string }) {
    return new Promise<void>((resolve, reject) => this.reads.push({ method, params, resolve, reject }));
  }
}
const flush = async () => {
  for (let i = 0; i < 8; i++) await Promise.resolve();
};
const snapshot: Snapshot = {
  history: null,
  queue_next: null,
  queue_range_id: null,
  scope: { kind: 'session', session_id: 'agent' },
  projects: [],
  sessions: [],
  turns: [],
  items: [],
  branches: [],
};
const range = (id: string) => ({
  range_id: id,
  session_id: 'agent',
  turn_id: 'turn',
  start: 0,
  end: 0,
  before: null,
  after: null,
});
describe('shared observation ownership', () => {
  it('keeps a failed restored session retryable without interrupting other scopes', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const first = owner.retain(snapshot.scope);
    const otherScope = { kind: 'session', session_id: 'other' } as const;
    const other = owner.retain(otherScope);
    await Promise.all([first.ready, other.ready]);
    owner.reset();

    const unavailable = new Error('Session unavailable');
    const subscribe = client.subscribe.bind(client);
    client.subscribe = (scope, ...callbacks) =>
      scope === snapshot.scope ? Promise.reject(unavailable) : subscribe(scope, ...callbacks);
    await owner.restore('sessions');
    expect(owner.sessionFailure('agent')).toBe(unavailable);
    expect(owner.isReady(snapshot.scope)).toBe(false);
    expect(owner.isReady(otherScope)).toBe(true);
    expect(client.disconnects).toBe(0);

    client.subscribe = subscribe;
    owner.retrySession('agent');
    owner.retrySession('agent');
    await first.ready;
    expect(owner.sessionFailure('agent')).toBeUndefined();
    expect(owner.isReady(snapshot.scope)).toBe(true);
    expect(client.calls).toHaveLength(4);
    first.release();
    other.release();
  });

  it('does not publish the failure of a released observation to its replacement', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    let fail!: (error: Error) => void;
    const failed = new Promise<string>((_, reject) => {
      fail = reject;
    });
    const subscribe = client.subscribe.bind(client);
    client.subscribe = () => failed;
    const old = owner.retain(snapshot.scope);
    const rejected = expect(old.ready).rejects.toThrow('Late failure');
    old.release();
    client.subscribe = subscribe;
    const current = owner.retain(snapshot.scope);
    await current.ready;
    fail(new Error('Late failure'));
    await rejected;
    expect(owner.sessionFailure('agent')).toBeUndefined();
    expect(owner.isReady(snapshot.scope)).toBe(true);
    current.release();
  });

  it('waits for range releases before allocating another page in the same observation', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const lease = owner.retain(snapshot.scope);
    await lease.ready;
    const released = owner.releaseRange('agent', 'cold-range');
    const read = owner.debugTurns('agent', null, null);
    await Promise.resolve();
    await Promise.resolve();
    expect(client.reads.map((call) => call.method)).toEqual(['subscription/releaseRange']);
    client.reads[0].resolve();
    await released;
    await Promise.resolve();
    await Promise.resolve();
    expect(client.reads.map((call) => call.method)).toEqual([
      'subscription/releaseRange',
      'session/debugTurns',
    ]);
    client.calls[0].page(client.reads[1].params.request_id, {
      kind: 'debug_turns',
      page: { branch_id: null, turns: [], before: null },
    });
    await read;
    client.reads[1].resolve();
    lease.release();
  });
  it('shares the same small history request across panes', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    owner.selectedBranch = () => 'branch';
    const lease = owner.retain(snapshot.scope);
    await lease.ready;
    const first = owner.history('agent', 'branch', { kind: 'latest' });
    const second = owner.history('agent', 'branch', { kind: 'latest' });
    await Promise.resolve();
    await Promise.resolve();
    expect(client.reads).toHaveLength(1);
    expect(client.reads[0].params).toMatchObject({
      branch_id: 'branch',
      position: { kind: 'latest' },
      limit: 5,
    });
    client.calls[0].page(client.reads[0].params.request_id, {
      kind: 'history',
      page: {
        range: {
          range_id: 'range',
          branch_id: 'branch',
          visible_cursor: null,
          visible_ends: [],
          messages_complete: true,
          turn_ids: [],
          before: null,
          after: null,
        },
        turns: [],
        items: [],
      },
    });
    await Promise.all([first, second]);
    client.reads[0].resolve();
    lease.release();
  });
  it('retries a failed range release against the same observation', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const lease = owner.retain(snapshot.scope);
    await lease.ready;
    const released = owner.releaseRange('agent', 'range');
    client.reads[0].reject(new Error('temporary failure'));
    await Promise.resolve();
    expect(client.reads).toHaveLength(2);
    expect(client.reads[1].params).toEqual(client.reads[0].params);
    client.reads[1].resolve();
    await released;
    lease.release();
  });
  it('reconnects after a live detail release fails twice and blocks reads until restoration', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    client.onDisconnect = () => owner.reset();
    const observation = owner.retain(snapshot.scope);
    await observation.ready;
    const first = owner.retainDetail('agent', 'agent', 'item');
    const second = owner.retainDetail('agent', 'agent', 'item');
    const loads = [first.load(), second.load()];
    await flush();
    const request = client.reads[0];
    client.calls[0].page(request.params.request_id, {
      kind: 'item_detail',
      range_id: 'old-detail',
      detail: { id: 'item' },
    } as ReadPage);
    await Promise.all(loads);
    request.resolve();
    first.release();
    expect(client.reads).toHaveLength(1);
    second.release();
    const reopened = owner.retainDetail('agent', 'agent', 'item');
    const failed = expect(reopened.load()).rejects.toThrow('release failed');
    await flush();
    expect(client.reads.map((call) => call.method)).toEqual([
      'session/itemDetail',
      'subscription/releaseRange',
    ]);
    client.reads[1].reject(new Error('release failed'));
    await flush();
    client.reads[2].reject(new Error('release failed'));
    await failed;
    expect(client.disconnects).toBe(1);
    await expect(owner.debugTurns('agent', null, null)).rejects.toThrow('会话观察尚未就绪');
    client.calls[0].page(request.params.request_id, {
      kind: 'item_detail',
      range_id: 'stale',
      detail: { id: 'item' },
    } as ReadPage);
    client.connected = true;
    const restored = owner.restore();
    await flush();
    expect(client.calls).toHaveLength(2);
    const next = client.reads.findLast((call) => call.method === 'session/itemDetail')!;
    expect(next).not.toBe(request);
    client.calls[1].page(next.params.request_id, {
      kind: 'item_detail',
      range_id: 'new-detail',
      detail: { id: 'item' },
    } as ReadPage);
    await restored;
    next.resolve();
    reopened.release();
    const release = client.reads.at(-1)!;
    expect(release.method).toBe('subscription/releaseRange');
    expect(release.params).toMatchObject({ range_id: 'new-detail' });
    release.resolve();
    await flush();
    expect(client.disconnects).toBe(1);
    observation.release();
  });
  it('ignores an obsolete release failure after the observation was replaced', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const old = owner.retain(snapshot.scope);
    await old.ready;
    const release = owner.releaseRange('agent', 'old');
    old.release();
    const current = owner.retain(snapshot.scope);
    await current.ready;
    client.reads[0].reject(new Error('old release failed'));
    await expect(release).resolves.toBeUndefined();
    expect(client.disconnects).toBe(0);
    expect(owner.isReady(snapshot.scope)).toBe(true);
    current.release();
  });
  it('installs a page once before its late acceptance response and shares demand', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const lease = owner.retain(snapshot.scope);
    await lease.ready;
    const installed: ReadPage[] = [];
    owner.page = (_, page) => installed.push(page);
    const first = owner.debugTurns('agent', null, null),
      second = owner.debugTurns('agent', null, null);
    await Promise.resolve();
    await Promise.resolve();
    expect(client.reads).toHaveLength(1);
    const page: ReadPage = { kind: 'debug_turns', page: { branch_id: null, turns: [], before: null } };
    client.calls[0].page(client.reads[0].params.request_id, page);
    await expect(first).resolves.toBe(page);
    await expect(second).resolves.toBe(page);
    client.reads[0].reject(new Error('late acceptance lost'));
    await Promise.resolve();
    expect(installed).toEqual([page]);
    lease.release();
  });
  it('rejects mismatched page kinds before publishing and releases only live ranges', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const lease = owner.retain(snapshot.scope);
    await lease.ready;
    const installed: ReadPage[] = [];
    owner.page = (_, page) => installed.push(page);
    const candidates: ReadPage[] = [
      { kind: 'item_detail', range_id: 'live-detail', detail: { id: 'item' } } as ReadPage,
      { kind: 'debug_items', page: { range: range('debug-range'), items: [] } },
    ];
    for (const page of candidates) {
      const read = owner.debugTurns('agent', null, null);
      const outcome = read.then(
        () => null,
        (error) => error,
      );
      await flush();
      const request = client.reads.at(-1)!;
      client.calls[0].page(request.params.request_id, page);
      request.resolve();
      client.reads.find((call) => call.method === 'subscription/releaseRange')?.resolve();
      expect(await outcome).toMatchObject({ message: '读取响应类型错误' });
    }
    expect(installed).toEqual([]);
    expect(
      client.reads.filter((call) => call.method === 'subscription/releaseRange').map((call) => call.params),
    ).toEqual([{ subscription_id: '1', range_id: 'live-detail' }]);
    lease.release();
  });
  it.each(['history', 'queue', 'timeline'] as const)(
    'releases a late %s page without handing it to projection after switching branches',
    async (kind) => {
      const client = new Client();
      client.connected = true;
      const owner = new Subscriptions(client as unknown as RpcClient);
      let branch = 'old';
      owner.selectedBranch = () => branch;
      const lease = owner.retain(snapshot.scope);
      await lease.ready;
      const installed: ReadPage[] = [];
      owner.page = (_, page) => installed.push(page);
      const read =
        kind === 'history'
          ? owner.history('agent', branch, { kind: 'latest' })
          : kind === 'queue'
            ? owner.queue('agent', branch, null)
            : owner.timeline('agent', 'agent', 'turn', { kind: 'latest' });
      const rejected = expect(read).rejects.toThrow('分支已变化');
      await flush();
      const page: ReadPage =
        kind === 'timeline'
          ? { kind, page: { range: range('late'), rows: [] } }
          : kind === 'queue'
            ? {
                kind,
                range_id: 'late',
                page: { branch_id: branch, after: null, next: null, turns: [], items: [] },
              }
            : {
                kind,
                page: {
                  range: {
                    range_id: 'late',
                    branch_id: branch,
                    visible_cursor: null,
                    visible_ends: [],
                    turn_ids: [],
                    messages_complete: true,
                    before: null,
                    after: null,
                  },
                  turns: [],
                  items: [],
                },
              };
      branch = 'new';
      const request = client.reads[0];
      client.calls[0].page(request.params.request_id, page);
      request.resolve();
      await rejected;
      expect(installed).toEqual([]);
      expect(client.reads[1].method).toBe('subscription/releaseRange');
      expect(client.reads[1].params).toMatchObject({ subscription_id: '1', range_id: 'late' });
      client.reads[1].resolve();
      lease.release();
    },
  );
  it('does not send a read whose observation was replaced while subscribing', async () => {
    const client = new Client();
    client.connected = true;
    let acceptOld!: (id: string) => void;
    const oldReply = new Promise<string>((resolve) => (acceptOld = resolve));
    const subscribe = client.subscribe.bind(client);
    client.subscribe = (...args) => {
      const first = client.calls.length === 0;
      const reply = subscribe(...args);
      return first ? oldReply : reply;
    };
    const owner = new Subscriptions(client as unknown as RpcClient);
    const lease = owner.retain(snapshot.scope);
    const pending = owner.debugTurns('agent', null, null).catch((error: Error) => error.message);
    owner.reset();
    await owner.restore();
    acceptOld('1');
    await flush();
    for (const read of client.reads) {
      client.calls[1].page(read.params.request_id, {
        kind: 'debug_turns',
        page: { branch_id: null, turns: [], before: null },
      });
      read.resolve();
    }
    expect(await pending).toBe('观察已变化');
    expect(client.reads).toEqual([]);
    lease.release();
  });

  it('ends pending reads on release and ignores an old generation page', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const lease = owner.retain(snapshot.scope);
    await lease.ready;
    const installed: ReadPage[] = [];
    owner.page = (_, page) => installed.push(page);
    const pending = owner.debugTurns('agent', null, null);
    const rejected = expect(pending).rejects.toThrow('观察已变化');
    await Promise.resolve();
    await Promise.resolve();
    owner.reset();
    await rejected;
    client.calls[0].page(client.reads[0].params.request_id, {
      kind: 'debug_turns',
      page: { branch_id: null, turns: [], before: null },
    });
    expect(installed).toEqual([]);
    lease.release();
  });
  it('never reactivates a released observation when its ready handle is read later', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const released = owner.retain(snapshot.scope);
    released.release();
    const current = owner.retain(snapshot.scope);
    await Promise.all([released.ready, current.ready]);
    expect(client.calls).toHaveLength(1);
    current.release();
    expect(client.released).toEqual(['1']);
  });

  it('reconciles project snapshots before restoring a deleted bound session', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const panel = owner.retain(snapshot.scope);
    await panel.ready;
    const project = owner.retain({ kind: 'project', project_id: 'p' });
    await project.ready;
    const seen: string[] = [];
    owner.change = () => seen.push('stale');
    owner.reset();
    client.subscribe = async (scope) => {
      expect(scope.kind).toBe('project');
      owner.forgetSession('agent');
      return 'restored-project';
    };
    await owner.restore();
    client.calls[0].change({ kind: 'session_deleted', session_id: 'agent' });
    expect(seen).toEqual([]);
    panel.release();
    project.release();
    expect(client.released).toContain('restored-project');
  });
  it('ignores a released handle after reset while another owner still holds the scope', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const released = owner.retain(snapshot.scope);
    const current = owner.retain(snapshot.scope);
    await released.ready;
    released.release();
    owner.reset();
    await released.ready;
    expect(client.calls).toHaveLength(1);
    await current.ready;
    expect(client.calls).toHaveLength(2);
    current.release();
    expect(client.released).toEqual(['2']);
  });
  it('cannot restore a forgotten session through a stale panel handle', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const panel = owner.retain(snapshot.scope);
    owner.forgetSession('agent');
    await panel.ready;
    expect(client.calls).toHaveLength(0);
    panel.release();
  });
  it('retires a forgotten observation once, without canceling reads on its replacement', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const retired: string[] = [];
    owner.released = (id) => retired.push(id);
    const old = owner.retain(snapshot.scope);
    await old.ready;
    const pending = owner.debugTurns('agent', null, null);
    const rejected = expect(pending).rejects.toThrow('会话观察已释放');
    await flush();
    owner.forgetSession('agent');
    await rejected;
    client.reads[0].resolve();

    const current = owner.retain(snapshot.scope);
    await current.ready;
    const fresh = owner.debugTurns('agent', null, null);
    const result = fresh.then(
      () => 'received',
      (error: Error) => error.message,
    );
    await flush();
    old.release();
    client.calls[1].page(client.reads[1].params.request_id, {
      kind: 'debug_turns',
      page: { branch_id: null, turns: [], before: null },
    });
    client.reads[1].resolve();
    expect(await result).toBe('received');
    expect(retired).toEqual(['agent']);
    expect(client.released).toEqual(['1']);
    current.release();
  });
  it('shares a scope and restores bound panels after disconnect without accepting old callbacks', async () => {
    const client = new Client();
    const owner = new Subscriptions(client as unknown as RpcClient);
    const seen: string[] = [];
    owner.install = () => seen.push('snapshot');
    owner.change = () => seen.push('change');
    const panel = owner.retain(snapshot.scope);
    await panel.ready;
    expect(client.calls).toHaveLength(0);
    client.connected = true;
    await owner.restore();
    const main = owner.retain(snapshot.scope);
    await main.ready;
    expect(client.calls).toHaveLength(1);
    main.release();
    expect(client.released).toEqual([]);
    owner.reset();
    await owner.restore();
    expect(client.calls).toHaveLength(2);
    client.calls[0].install(snapshot);
    client.calls[0].change({ kind: 'session_deleted', session_id: 'old' });
    expect(seen).toEqual([]);
    client.calls[1].install(snapshot);
    client.calls[1].change({ kind: 'session_deleted', session_id: 'new' });
    expect(seen).toEqual(['snapshot', 'change']);
    panel.release();
    expect(client.released).toEqual(['2']);
  });
  it('releases a scope removed while its snapshot is pending', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    let resolve!: (id: string) => void;
    client.subscribe = async () =>
      new Promise<string>((done) => {
        resolve = done;
      });
    const observation = owner.retain(snapshot.scope);
    const ready = observation.ready;
    observation.release();
    resolve('pending');
    await ready;
    expect(client.released).toEqual(['pending']);
  });
  it('retains every project rather than replacing older subscriptions', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const held = Array.from({ length: 25 }, (_, i) =>
      owner.retain({ kind: 'project', project_id: String(i) }),
    );
    await Promise.all(held.map((h) => h.ready));
    expect(client.calls).toHaveLength(25);
    expect(client.released).toEqual([]);
    held.forEach((h) => h.release());
    expect(client.released).toHaveLength(25);
  });
  it('derives readiness from the live shared lease and invalidates it on disconnect', async () => {
    const client = new Client();
    client.connected = true;
    const owner = new Subscriptions(client as unknown as RpcClient);
    const first = owner.retain(snapshot.scope);
    expect(owner.isReady(snapshot.scope)).toBe(false);
    await first.ready;
    const second = owner.retain(snapshot.scope);
    expect(owner.isReady(snapshot.scope)).toBe(true);
    first.release();
    expect(owner.isReady(snapshot.scope)).toBe(true);
    owner.reset();
    expect(owner.isReady(snapshot.scope)).toBe(false);
    await owner.restore();
    expect(owner.isReady(snapshot.scope)).toBe(true);
    second.release();
    expect(owner.isReady(snapshot.scope)).toBe(false);
  });
});
