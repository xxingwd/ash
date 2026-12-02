import { describe, expect, it, vi } from 'vite-plus/test';
import { Subscriptions } from './subscriptions';
import { readerMetadata } from './reader-test-metadata';
import type { RpcClient } from './rpc';
import type { ItemDetail } from './protocol';

function fixture() {
  const reads: { params: Record<string, string>; resolve: (detail: ItemDetail) => void }[] = [];
  const client = {
    connected: true,
    subscribe: async () => 'observation',
    unsubscribe: async () => {},
    call: (method: string, params: Record<string, string>) =>
      readerMetadata(method, params) ?? new Promise<ItemDetail>((resolve) => reads.push({ params, resolve })),
  };
  const subscriptions = new Subscriptions(client as unknown as RpcClient);
  let branch = 'branch';
  subscriptions.selectedBranch = () => branch;
  const cache = subscriptions.directory.content('owner').details;
  const observation = subscriptions.retain({ kind: 'session', session_id: 'reader' });
  const detail = (text: string): ItemDetail => ({
    id: 'item',
    turn_id: 'turn',
    position: 0,
    durability: 'temporary',
    body: { kind: 'reasoning', text, elapsed_seconds: 0 },
  });
  return {
    subscriptions,
    observation,
    reads,
    cache,
    detail,
    setBranch: (value: string) => {
      branch = value;
    },
  };
}
describe('direct detail demand', () => {
  it('sends explicit observed session and target branch, deduplicates and refreshes invalidated reads', async () => {
    const { subscriptions, observation, reads, cache, detail } = fixture();
    await observation.ready;
    const first = subscriptions.retainDetail('reader', 'owner', 'item');
    const second = subscriptions.retainDetail('reader', 'owner', 'item');
    const a = first.load(),
      b = second.load();
    expect(reads[0].params).toEqual({
      observed_session_id: 'reader',
      session_id: 'owner',
      branch_id: 'branch',
      item_id: 'item',
    });
    expect(reads).toHaveLength(1);
    subscriptions.detailChanged('owner', 'item');
    reads[0].resolve(detail('old'));
    await vi.waitFor(() => expect(reads).toHaveLength(2));
    expect(cache.get('branch', 'item')).toBeUndefined();
    reads[1].resolve(detail('new'));
    await Promise.all([a, b]);
    expect(cache.get('branch', 'item')).toEqual(detail('new'));
    first.release();
    second.release();
    observation.release();
  });
  it('retains confirmed content across disconnect, revalidates, and preserves unchanged identity', async () => {
    const { subscriptions, observation, reads, cache, detail } = fixture();
    await observation.ready;
    const original = subscriptions.retainDetail('reader', 'owner', 'item');
    const first = original.load();
    reads[0].resolve({ ...detail('confirmed'), durability: 'confirmed' });
    const confirmed = await first;
    original.release();
    subscriptions.reset();
    expect(cache.get('branch', 'item')).toBe(confirmed);
    await observation.ready;
    const reader = subscriptions.retainDetail('reader', 'owner', 'item');
    const refresh = reader.load();
    expect(reads).toHaveLength(2);
    expect(cache.get('branch', 'item')).toBe(confirmed);
    reads[1].resolve({ ...detail('confirmed'), durability: 'confirmed' });
    expect(await refresh).toBe(confirmed);
    reader.release();
    observation.release();
  });
  it('does not reuse a confirmed detail on another branch', async () => {
    const { subscriptions, observation, reads, cache, detail, setBranch } = fixture();
    await observation.ready;
    cache.put('branch', { ...detail('confirmed'), durability: 'confirmed' });
    setBranch('new');
    const reader = subscriptions.retainDetail('reader', 'owner', 'item');
    const loaded = reader.load();
    expect(reads[0].params.branch_id).toBe('new');
    expect(cache.get('new', 'item')).toBeUndefined();
    reads[0].resolve(detail('active'));
    await loaded;
    reader.release();
    expect(cache.get('new', 'item')).toBeUndefined();
    expect(cache.get('branch', 'item')?.durability).toBe('confirmed');
    observation.release();
  });
  it.each(['closed', 'branch', 'removed', 'reset'] as const)(
    'does not install a response after %s',
    async (cause) => {
      const { subscriptions, observation, reads, cache, detail, setBranch } = fixture();
      await observation.ready;
      const lease = subscriptions.retainDetail('reader', 'owner', 'item');
      const pending = lease.load();
      const result = pending.then(
        () => 'ok',
        () => 'stale',
      );
      if (cause === 'closed') lease.release();
      if (cause === 'branch') setBranch('new');
      if (cause === 'removed') subscriptions.detailRemoved('owner', 'item');
      if (cause === 'reset') subscriptions.reset();
      reads[0].resolve(detail('stale'));
      expect(await result).toBe(cause === 'closed' ? 'ok' : 'stale');
      expect(cache.get('branch', 'item')).toBeUndefined();
      lease.release();
      observation.release();
    },
  );
});
