import type { ScopeFacts } from './state';
import { describe, expect, it, vi } from 'vite-plus/test';
import { Subscriptions } from './subscriptions';
import { HistoryReader } from './history-reader';
import { QueueReader } from './queue-reader';
import { SessionDirectory } from './state';
import { RpcError, type RpcClient } from './rpc';
import type { Change, Scope, Session } from './protocol';
class Client {
  connected = false;
  calls: {
    scope: Scope;
    change: (c: Change) => void;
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
  async subscribe(scope: Scope, change: (c: Change) => void) {
    const id = String(this.calls.length + 1);
    this.calls.push({ scope, change, id });
    return id;
  }
  async unsubscribe(scope: Scope) {
    this.released.push(JSON.stringify(scope));
  }
  async call(method: string, params: { session_id?: string; project_id?: string } = {}): Promise<unknown> {
    if (method === 'session/read') return { id: params.session_id, project_id: 'p' };
    if (method === 'project/read') return { id: params.project_id };
    return [];
  }
}
function deferredProject() {
  let resolve!: (value: { id: string; name: string }) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<{ id: string; name: string }>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}
const snapshot: ScopeFacts = {
  scope: { kind: 'session', session_id: 'agent' },
  projects: [],
  sessions: [],
  branches: [],
};
describe('metadata invalidation', () => {
  it('exposes a failed directory read without blocking a later retry', async () => {
    const client = new Client();
    client.connected = true;
    const call = vi.spyOn(client, 'call').mockRejectedValueOnce(new Error('directory unavailable'));
    const owner = new Subscriptions(client as unknown as RpcClient);
    const scope = { kind: 'projects' } as const;
    const handle = owner.retain(scope);
    await expect(handle.ready).rejects.toThrow('directory unavailable');
    expect(owner.isFailed(scope)).toBe(true);
    expect(owner.isReady(scope)).toBe(false);
    await handle.ready;
    expect(owner.isFailed(scope)).toBe(false);
    expect(owner.isReady(scope)).toBe(true);
    expect(call).toHaveBeenCalledTimes(2);
    handle.release();
  });
  it('opens the conversation before the member snapshot and refreshes only the changed member', async () => {
    const root = { id: 'r', root_id: 'r', parent_id: null, project_id: 'p', revision: '1' } as Session;
    const child = { id: 'c', root_id: 'r', parent_id: 'r', project_id: 'p', revision: '1' } as Session;
    let resolveBaseline!: (rows: Session[]) => void;
    const baseline = new Promise<Session[]>((resolve) => {
      resolveBaseline = resolve;
    });
    let event!: (change: Change) => void;
    const call = vi.fn(async (method: string, params: { session_id?: string }) => {
      if (method === 'session/read') return params.session_id === 'r' ? root : { ...child, revision: '2' };
      if (method === 'project/read') return { id: 'p' };
      if (method === 'session/branches') return [];
      if (method === 'session/collaboration') return baseline;
      throw new Error(`Unexpected ${method}`);
    });
    const client = {
      connected: true,
      call,
      subscribe: async (_scope: Scope, handler: (change: Change) => void) => {
        event = handler;
      },
      unsubscribe: async () => {},
    };
    const directory = new SessionDirectory();
    const owner = new Subscriptions(client as unknown as RpcClient, directory);
    owner.metadata = (metadata) => directory.installMetadata(metadata);
    owner.opened = vi.fn();
    owner.ready = vi.fn();
    const tree = owner.retainCollaboration('r');
    const treeReady = tree.ready;
    await vi.waitFor(() => expect(call).toHaveBeenCalledWith('session/collaboration', { session_id: 'r' }));
    expect(owner.opened).not.toHaveBeenCalled();
    const handle = owner.retain({ kind: 'session', session_id: 'r' });
    await handle.ready;
    expect(owner.ready).toHaveBeenCalledWith('r');
    expect(directory.sessions.has('c')).toBe(false);
    event({ kind: 'session_changed', session_id: 'c' });
    event({ kind: 'session_changed', session_id: 'c' });
    resolveBaseline([root, child]);
    await treeReady;
    await vi.waitFor(() => expect(directory.sessions.get('c')?.revision).toBe('2'));
    expect(call.mock.calls.filter(([method]) => method === 'session/collaboration')).toHaveLength(1);
    expect(call.mock.calls.filter(([, params]) => params.session_id === 'c')).toEqual([
      ['session/read', { session_id: 'c' }],
    ]);
    handle.release();
    tree.release();
  });
  it('reissues a stale initial read after a hint and installs only the current rows', async () => {
    let event!: (value: Change) => void;
    const reads: Array<(value: unknown) => void> = [];
    const client = {
      connected: true,
      subscribe: async (_scope: Scope, handler: (value: Change) => void) => {
        event = handler;
      },
      unsubscribe: async () => {},
      call: () => new Promise((resolve) => reads.push(resolve)),
    };
    const owner = new Subscriptions(client as unknown as RpcClient);
    const installed = vi.fn();
    owner.metadata = installed;
    const handle = owner.retain({ kind: 'projects' });
    const pending = handle.ready;
    await vi.waitFor(() => expect(reads).toHaveLength(1));
    event({ kind: 'projects_changed' });
    reads[0]([{ id: 'stale' }]);
    await vi.waitFor(() => expect(reads).toHaveLength(2));
    expect(installed).not.toHaveBeenCalled();
    reads[1]([{ id: 'fresh' }]);
    await pending;
    expect(installed).toHaveBeenCalledOnce();
    expect(installed.mock.calls[0][0].projects).toEqual([{ id: 'fresh' }]);
    handle.release();
  });
  it('preserves a session learned while an old project list is in flight, and confirms offline deletion', async () => {
    let resolveList!: (rows: Session[]) => void;
    const directory = new SessionDirectory();
    const old = { id: 'old', project_id: 'p', revision: '1' } as Session;
    const live = { id: 'live', project_id: 'p', revision: '1' } as Session;
    const still = { id: 'still', project_id: 'p', revision: '1' } as Session;
    directory.putSession(old);
    directory.putSession(still);
    const client = {
      connected: true,
      subscribe: async () => {},
      unsubscribe: async () => {},
      call: async (method: string, params: { session_id?: string }) => {
        if (method === 'project/read') return { id: 'p' };
        if (method === 'project/sessions')
          return new Promise<Session[]>((resolve) => {
            resolveList = resolve;
          });
        if (method === 'session/read' && params.session_id === 'old')
          throw new RpcError('missing', 'NotFound');
        if (method === 'session/read' && params.session_id === 'still') return still;
        throw new Error(`unexpected ${method}`);
      },
    };
    const owner = new Subscriptions(client as unknown as RpcClient, directory);
    owner.metadata = (value) => directory.installMetadata(value);
    owner.change = (event) => directory.apply(event);
    const handle = owner.retain({ kind: 'project', project_id: 'p' });
    const pending = handle.ready;
    await vi.waitFor(() => expect(resolveList).toBeDefined());
    directory.putSession(live);
    const content = directory.content('live');
    resolveList([]);
    await pending;
    expect(directory.sessionPresence('old')).toBe('deleted');
    expect(directory.sessions.get('still')).toBe(still);
    expect(directory.sessions.get('live')).toBe(live);
    expect(directory.content('live')).toBe(content);
    handle.release();
  });
  it('retries a branch list read when the revision changes even if the selected branch returns to the same ID', async () => {
    const old = { id: 's', project_id: 'p', revision: '1', selected_branch_id: 'b' };
    const fresh = { ...old, revision: '2' };
    let sessionReads = 0,
      branchReads = 0;
    const client = {
      connected: true,
      subscribe: async () => {},
      unsubscribe: async () => {},
      call: async (method: string) => {
        if (method === 'session/read') return ++sessionReads === 1 ? old : fresh;
        if (method === 'session/branches')
          return [{ id: ++branchReads === 1 ? 'old' : 'new', session_id: 's' }];
        if (method === 'session/collaboration') return [];
        if (method === 'project/read') return { id: 'p' };
        throw new Error(`unexpected ${method}`);
      },
    };
    const owner = new Subscriptions(client as unknown as RpcClient);
    const installed = vi.fn();
    owner.metadata = installed;
    const handle = owner.retain({ kind: 'session', session_id: 's' });
    await handle.ready;
    expect(branchReads).toBe(2);
    expect(installed).toHaveBeenCalledOnce();
    expect(installed.mock.calls[0][0]).toMatchObject({ sessions: [fresh], branches: [{ id: 'new' }] });
    handle.release();
  });
  it('reads history, queue and process with a known target before subscribe ACK', async () => {
    let acknowledge!: () => void;
    const reads: string[] = [];
    const client = {
      connected: true,
      subscribe: () =>
        new Promise<void>((resolve) => {
          acknowledge = resolve;
        }),
      unsubscribe: async () => {},
      call: async (method: string, params: Record<string, string>) => {
        reads.push(method);
        switch (method) {
          case 'session/history':
            return {
              range: {
                branch_id: 'b',
                turn_ids: [],
                visible_ends: [],
                visible_cursor: null,
                messages_complete: true,
                before: null,
                after: null,
              },
              turns: [],
              items: [],
            };
          case 'session/queue':
            return { branch_id: 'b', after: null, turns: [], items: [], next: null };
          case 'session/timeline':
            return {
              range: { session_id: 's', turn_id: 't', start: 0, end: 0, before: null, after: null },
              rows: [],
            };
          case 'session/read':
            return { id: 's', project_id: 'p' };
          case 'project/read':
            return { id: params.project_id };
          default:
            return [];
        }
      },
    };
    const directory = new SessionDirectory();
    directory.putSession({ id: 's', selected_branch_id: 'b', revision: '1' } as Session);
    const rpc = client as unknown as RpcClient;
    const owner = new Subscriptions(rpc, directory);
    owner.selectedBranch = () => 'b';
    owner.opened = (id) => directory.content(id).observe();
    owner.targetBranchScope = (id) => directory.content(id).branchScope;
    const handle = owner.retain({ kind: 'session', session_id: 's' });
    const ready = handle.ready;
    const history = new HistoryReader(directory, rpc, owner);
    const queue = new QueueReader(directory, rpc, owner, () => 0);
    await Promise.all([
      history.invalidate('s'),
      queue.invalidate('s'),
      owner.timeline('s', 's', 't', { kind: 'latest' }),
    ]);
    expect(reads).toEqual(expect.arrayContaining(['session/history', 'session/queue', 'session/timeline']));
    expect(owner.isReady({ kind: 'session', session_id: 's' })).toBe(false);
    acknowledge();
    await ready;
    handle.release();
  });
  it('starts an ordinary exact detail read before the subscribe acknowledgement', async () => {
    let acknowledge!: () => void;
    const reads: string[] = [];
    const client = {
      connected: true,
      subscribe: () =>
        new Promise<void>((resolve) => {
          acknowledge = resolve;
        }),
      unsubscribe: async () => {},
      call: async (method: string, params: Record<string, string>) => {
        reads.push(method);
        if (method === 'session/itemDetail')
          return {
            id: params.item_id,
            turn_id: 't',
            position: 0,
            durability: 'confirmed',
            body: { kind: 'reasoning', text: 'detail', elapsed_seconds: 1 },
          };
        if (method === 'session/read') return { id: params.session_id, project_id: 'p' };
        if (method === 'project/read') return { id: 'p' };
        return [];
      },
    };
    const owner = new Subscriptions(client as unknown as RpcClient);
    owner.selectedBranch = () => 'b';
    const handle = owner.retain({ kind: 'session', session_id: 's' });
    const ready = handle.ready;
    const detail = owner.retainDetail('s', 's', 'item');
    await detail.load();
    expect(reads).toEqual(['session/itemDetail']);
    expect(owner.isReady({ kind: 'session', session_id: 's' })).toBe(false);
    acknowledge();
    await ready;
    detail.release();
    handle.release();
  });
  it('loads internal workspace sessions even when the project is unlisted', async () => {
    const client = {
      connected: true,
      subscribe: async () => {},
      unsubscribe: async () => {},
      call: async (method: string) => {
        if (method === 'project/read') throw new RpcError('unlisted', 'NotFound');
        if (method === 'project/sessions') return [{ id: 'thread', project_id: 'internal' }];
        throw new Error(`unexpected ${method}`);
      },
    };
    const owner = new Subscriptions(client as unknown as RpcClient);
    const installed = vi.fn();
    owner.metadata = installed;
    const handle = owner.retain({ kind: 'project', project_id: 'internal' });
    await handle.ready;
    expect(installed.mock.calls[0][0]).toMatchObject({ projects: [], sessions: [{ id: 'thread' }] });
    handle.release();
  });
  it.each(['shared', 'invalidated', 'unlisted'] as const)(
    'shares project reads across project and session scopes (%s)',
    async (scenario) => {
      const client = new Client();
      client.connected = true;
      const reads: ReturnType<typeof deferredProject>[] = [];
      vi.spyOn(client, 'call').mockImplementation(async (method) => {
        if (method === 'session/read') return { id: 's', project_id: 'p', revision: '1' };
        if (method === 'project/sessions') return [{ id: 's', project_id: 'p' }];
        if (method !== 'project/read') return [];
        const pending = deferredProject();
        reads.push(pending);
        return pending.promise;
      });
      const owner = new Subscriptions(client as unknown as RpcClient);
      const installed = vi.fn<(value: ScopeFacts) => void>();
      owner.metadata = installed;
      const project = owner.retain({ kind: 'project', project_id: 'p' });
      const session = owner.retain({ kind: 'session', session_id: 's' });
      const ready = Promise.all([project.ready, session.ready]);
      await vi.waitFor(() => expect(reads).toHaveLength(1));
      const fresh = { id: 'p', name: 'fresh' };
      if (scenario === 'invalidated') {
        client.calls[0].change({ kind: 'project_changed', project_id: 'p' });
        reads[0].resolve({ id: 'p', name: 'stale' });
        await vi.waitFor(() => expect(reads).toHaveLength(2));
        expect(installed).not.toHaveBeenCalled();
        reads[1].resolve(fresh);
      } else if (scenario === 'unlisted') {
        reads[0].reject(new RpcError('unlisted', 'NotFound'));
      } else {
        reads[0].resolve(fresh);
      }
      await ready;
      expect(reads).toHaveLength(scenario === 'invalidated' ? 2 : 1);
      expect(installed.mock.calls.map(([value]) => value.scope.kind).sort()).toEqual(['project', 'session']);
      for (const [value] of installed.mock.calls) {
        expect(value.projects).toEqual(scenario === 'unlisted' ? [] : [fresh]);
        expect(value.sessions).toMatchObject([{ id: 's' }]);
      }
      project.release();
      session.release();
    },
  );
  it('keeps an old connection response from replacing or clearing a shared project read after reset', async () => {
    const client = new Client();
    client.connected = true;
    const reads: ReturnType<typeof deferredProject>[] = [];
    const call = vi.spyOn(client, 'call').mockImplementation(async (method) => {
      if (method === 'session/read') return { id: 's', project_id: 'p', revision: '1' };
      if (method !== 'project/read') return [];
      const pending = deferredProject();
      reads.push(pending);
      return pending.promise;
    });
    const owner = new Subscriptions(client as unknown as RpcClient);
    const installed = vi.fn<(value: ScopeFacts) => void>();
    owner.metadata = installed;
    const project = owner.retain({ kind: 'project', project_id: 'p' });
    const old = project.ready;
    await vi.waitFor(() => expect(reads).toHaveLength(1));
    owner.reset();
    const next = project.ready;
    await vi.waitFor(() => expect(reads).toHaveLength(2));
    reads[0].resolve({ id: 'p', name: 'stale' });
    await old;
    expect(installed).not.toHaveBeenCalled();
    const session = owner.retain({ kind: 'session', session_id: 's' });
    const both = Promise.all([next, session.ready]);
    const fresh = { id: 'p', name: 'fresh' };
    await vi.waitFor(() => expect(call).toHaveBeenCalledWith('session/branches', { session_id: 's' }));
    reads[1].resolve(fresh);
    await both;
    expect(reads).toHaveLength(2);
    expect(installed).toHaveBeenCalledTimes(2);
    for (const [value] of installed.mock.calls) expect(value.projects).toEqual([fresh]);
    project.release();
    session.release();
  });
  it('retains session and branch metadata for an unlisted internal workspace', async () => {
    const client = {
      connected: true,
      subscribe: async () => {},
      unsubscribe: async () => {},
      call: async (method: string) => {
        switch (method) {
          case 'session/read':
            return { id: 's', project_id: 'internal' };
          case 'session/collaboration':
            return [{ id: 's', project_id: 'internal' }];
          case 'session/branches':
            return [{ id: 'b', session_id: 's' }];
          case 'project/read':
            throw new RpcError('unlisted', 'NotFound');
          default:
            throw new Error(`unexpected ${method}`);
        }
      },
    };
    const owner = new Subscriptions(client as unknown as RpcClient);
    const installed = vi.fn();
    owner.metadata = installed;
    const handle = owner.retain({ kind: 'session', session_id: 's' });
    await handle.ready;
    expect(installed.mock.calls[0][0]).toMatchObject({
      projects: [],
      sessions: [{ id: 's' }],
      branches: [{ id: 'b' }],
    });
    handle.release();
  });
  it('absorbs deletions while the initial project directory is in flight', async () => {
    let event!: (value: Change) => void;
    const reads: Array<(value: unknown) => void> = [];
    const client = {
      connected: true,
      subscribe: async (_scope: Scope, handler: (value: Change) => void) => {
        event = handler;
      },
      unsubscribe: async () => {},
      call: (method: string) =>
        method === 'project/read'
          ? Promise.resolve({ id: 'p' })
          : new Promise((resolve) => reads.push(resolve)),
    };
    const directory = new SessionDirectory();
    const owner = new Subscriptions(client as unknown as RpcClient, directory);
    owner.metadata = (metadata) => directory.installMetadata(metadata);
    owner.change = (event) => directory.apply(event);
    const handle = owner.retain({ kind: 'project', project_id: 'p' });
    const pending = handle.ready;
    await vi.waitFor(() => expect(reads).toHaveLength(1));
    event({ kind: 'session_deleted', session_id: 'gone' });
    expect(directory.sessionPresence('gone')).toBe('deleted');
    reads[0]([{ id: 'gone', revision: '1' }]);
    await pending;
    expect(reads).toHaveLength(1);
    expect(directory.sessionPresence('gone')).toBe('deleted');
    handle.release();
  });
  it('ignores metadata that resolves after its scope is released', async () => {
    let resolve!: (value: unknown) => void;
    const client = {
      connected: true,
      subscribe: async () => {},
      unsubscribe: async () => {},
      call: () =>
        new Promise((done) => {
          resolve = done;
        }),
    };
    const owner = new Subscriptions(client as unknown as RpcClient);
    const installed = vi.fn();
    owner.metadata = installed;
    const handle = owner.retain({ kind: 'projects' });
    const pending = handle.ready;
    await vi.waitFor(() => expect(resolve).toBeDefined());
    handle.release();
    resolve([{ id: 'stale' }]);
    await pending;
    expect(installed).not.toHaveBeenCalled();
  });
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
    expect(client.released).toEqual([JSON.stringify(snapshot.scope)]);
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
    expect(client.released).toContain(JSON.stringify({ kind: 'project', project_id: 'p' }));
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
    expect(client.released).toEqual([JSON.stringify(snapshot.scope)]);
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
  it('shares a scope and restores bound panels after disconnect without accepting old callbacks', async () => {
    const client = new Client();
    const owner = new Subscriptions(client as unknown as RpcClient);
    const seen: string[] = [];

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
    client.calls[0].change({ kind: 'session_deleted', session_id: 'old' });
    expect(seen).toEqual([]);
    client.calls[1].change({ kind: 'session_deleted', session_id: 'new' });
    expect(seen).toEqual(['change']);
    panel.release();
    expect(client.released).toEqual([JSON.stringify(snapshot.scope)]);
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
    expect(client.released).toEqual([JSON.stringify(snapshot.scope)]);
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
