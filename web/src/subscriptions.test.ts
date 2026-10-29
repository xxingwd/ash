import { describe, expect, it } from 'vitest';
import { Subscriptions } from './subscriptions';
import type { RpcClient } from './rpc';
import type { Change, Scope, Snapshot } from './protocol';
class Client {
  connected = false;
  calls: { scope: Scope; install: (s: Snapshot) => void; change: (c: Change) => void; id: string }[] = [];
  released: string[] = [];
  async subscribe(scope: Scope, install: (s: Snapshot) => void, change: (c: Change) => void) {
    const id = String(this.calls.length + 1);
    this.calls.push({ scope, install, change, id });
    return id;
  }
  async unsubscribe(id: string) {
    this.released.push(id);
  }
}
const snapshot: Snapshot = {
  scope: { kind: 'session', session_id: 'agent' },
  projects: [],
  sessions: [],
  messages: [],
  branches: [],
};
describe('shared observation ownership', () => {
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
    client.calls[0].change({ kind: 'preferences', model: 'old' });
    expect(seen).toEqual([]);
    client.calls[1].install(snapshot);
    client.calls[1].change({ kind: 'preferences', model: 'new' });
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
