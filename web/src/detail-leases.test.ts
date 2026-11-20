import { describe, expect, it } from 'vite-plus/test';
import { Subscriptions } from './subscriptions';
import { Projection } from './state';
import type { RpcClient } from './rpc';
import type { ReadPage, Scope, Snapshot, Change } from './protocol';

class Client {
  connected = true;
  page?: (request: string, page: ReadPage) => void;
  reads: { method: string; params: Record<string, string> }[] = [];
  onCall?: (call: (typeof this.reads)[number]) => void;
  async subscribe(
    _scope: Scope,
    _install: (snapshot: Snapshot) => void,
    _change: (change: Change) => void,
    page: (id: string, value: ReadPage) => void,
  ) {
    this.page = page;
    return 'observation';
  }
  async unsubscribe() {}
  async call(method: string, params: Record<string, string>) {
    const call = { method, params };
    this.reads.push(call);
    this.onCall?.(call);
  }
}
describe('item detail leases', () => {
  it('does not start a read through a released handle', async () => {
    const client = new Client();
    const subscriptions = new Subscriptions(client as unknown as RpcClient);
    const observation = subscriptions.retain({ kind: 'session', session_id: 's' });
    await observation.ready;
    const detail = subscriptions.retainDetail('s', 's', 'i');
    detail.release();
    const load = detail.load();
    await Promise.resolve();
    await Promise.resolve();
    // Settle the request if the stale handle incorrectly sent one.
    const request = client.reads[0];
    if (request)
      client.page?.(request.params.request_id, {
        kind: 'error',
        error: { kind: 'NotFound', message: 'Unexpected detail read', item_id: null },
      });
    await load;
    expect(client.reads).toEqual([]);
    observation.release();
  });

  it('keeps the observed session and owning session distinct when restoring details', async () => {
    const client = new Client();
    const subscriptions = new Subscriptions(client as unknown as RpcClient);
    const observation = subscriptions.retain({ kind: 'session', session_id: 'reader' });
    await observation.ready;
    const lease = subscriptions.retainDetail('reader', 'owner', 'item');
    const load = lease.load();
    await Promise.resolve();
    await Promise.resolve();
    client.page?.(client.reads[0].params.request_id, {
      kind: 'item_detail',
      range_id: 'first-range',
      detail: { id: 'item' },
    } as unknown as ReadPage);
    await load;
    subscriptions.reset();
    client.reads.length = 0;
    const sent = new Promise<(typeof client.reads)[number]>((resolve) => {
      client.onCall = resolve;
    });
    const restore = subscriptions.restore();
    const request = await sent;
    client.onCall = undefined;
    expect(request).toMatchObject({
      method: 'session/itemDetail',
      params: { subscription_id: 'observation', session_id: 'owner', item_id: 'item' },
    });
    client.page?.(request.params.request_id, {
      kind: 'item_detail',
      range_id: 'restored-range',
      detail: { id: 'item' },
    } as unknown as ReadPage);
    await restore;
    lease.release();
    expect(client.reads.at(-1)).toEqual({
      method: 'subscription/releaseRange',
      params: { subscription_id: 'observation', range_id: 'restored-range' },
    });
    observation.release();
  });
  it('keeps an in-flight lease when another pane acquires it before the response', async () => {
    const client = new Client();
    const subscriptions = new Subscriptions(client as unknown as RpcClient);
    const observation = subscriptions.retain({ kind: 'session', session_id: 's' });
    await observation.ready;
    const first = subscriptions.retainDetail('s', 's', 'i');
    const initial = first.load();
    await Promise.resolve();
    await Promise.resolve();
    first.release();
    const second = subscriptions.retainDetail('s', 's', 'i');
    const next = second.load();
    client.page?.(client.reads[0].params.request_id, {
      kind: 'item_detail',
      range_id: 'lease',
      detail: { id: 'i' },
    } as unknown as ReadPage);
    await Promise.all([initial, next]);
    expect(client.reads.filter((read) => read.method === 'subscription/releaseRange')).toHaveLength(0);
    second.release();
    expect(client.reads.filter((read) => read.method === 'subscription/releaseRange')).toHaveLength(1);
    observation.release();
  });
  it('rejects a group member page when the selected branch changed while it was in flight', async () => {
    const client = new Client();
    const subscriptions = new Subscriptions(client as unknown as RpcClient);
    let branch = 'old';
    subscriptions.selectedBranch = () => branch;
    const facts = new Projection();
    subscriptions.page = (session, page, branch) => facts.page(session, page, branch);
    const observation = subscriptions.retain({ kind: 'session', session_id: 's' });
    await observation.ready;
    const cursor = { turn_id: 'turn', item_id: 'i', position: 0 };
    const pending = subscriptions.groupItems(
      's',
      's',
      'turn',
      { start: cursor, end: cursor },
      {
        kind: 'latest',
      },
    );
    const rejected = expect(pending).rejects.toThrow('分支已变化');
    await Promise.resolve();
    await Promise.resolve();
    branch = 'new';
    client.page?.(client.reads[0].params.request_id, {
      kind: 'items',
      page: {
        range: { range_id: 'stale', session_id: 's', turn_id: 'turn', start: 0, end: 1 },
        items: [{ id: 'hidden', turn_id: 'turn', position: 0 }],
      },
    } as unknown as ReadPage);
    await rejected;
    expect(facts.items.has('hidden')).toBe(false);
    expect(facts.itemRanges.has('stale')).toBe(false);
    expect(client.reads.some((read) => read.method === 'subscription/releaseRange')).toBe(true);
    observation.release();
  });
  it('shares a detail read and releases it only after the last pane', async () => {
    const client = new Client();
    const subscriptions = new Subscriptions(client as unknown as RpcClient);
    const observation = subscriptions.retain({ kind: 'session', session_id: 's' });
    await observation.ready;
    const first = subscriptions.retainDetail('s', 's', 'i');
    const second = subscriptions.retainDetail('s', 's', 'i');
    const loads = [first.load(), second.load()];
    await Promise.resolve();
    await Promise.resolve();
    expect(client.reads.filter((read) => read.method === 'session/itemDetail')).toHaveLength(1);
    const request = client.reads[0].params.request_id;
    client.page?.(request, {
      kind: 'item_detail',
      range_id: 'lease',
      detail: { id: 'i' },
    } as unknown as ReadPage);
    await Promise.all(loads);
    first.release();
    expect(client.reads.filter((read) => read.method === 'subscription/releaseRange')).toHaveLength(0);
    second.release();
    expect(client.reads.filter((read) => read.method === 'subscription/releaseRange')).toHaveLength(1);
    observation.release();
  });
});
