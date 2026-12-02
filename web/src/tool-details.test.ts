import { describe, expect, it } from 'vite-plus/test';
import { Subscriptions } from './subscriptions';
import { readerMetadata } from './reader-test-metadata';
import type { RpcClient } from './rpc';
import type { ItemDetail, Scope } from './protocol';

class Client {
  connected = true;
  reads: {
    method: string;
    params: Record<string, string>;
    resolve: (value: unknown) => void;
    reject: (error: Error) => void;
  }[] = [];
  async subscribe(_scope: Scope) {
    return 'observation';
  }
  async unsubscribe() {}
  async call(method: string, params: Record<string, string>) {
    const metadata = readerMetadata(method, params);
    if (metadata !== undefined) return metadata;
    return new Promise((resolve, reject) => this.reads.push({ method, params, resolve, reject }));
  }
}
const detail = (id: string): ItemDetail => ({
  id,
  turn_id: 'turn',
  position: 0,
  durability: 'confirmed',
  body: { kind: 'tool', call_id: 'call', name: 'bash', input: { command: 'pwd' }, result: { success: true } },
});
const settle = async () => {
  await Promise.resolve();
  await Promise.resolve();
};
async function fixture() {
  const client = new Client(),
    subscriptions = new Subscriptions(client as unknown as RpcClient);
  subscriptions.selectedBranch = () => 'b';
  const cache = subscriptions.directory.content('s').details;
  const observation = subscriptions.retain({ kind: 'session', session_id: 's' });
  await observation.ready;
  const respond = (index: number, value: ItemDetail) => client.reads[index].resolve(value);
  return { client, cache, subscriptions, observation, respond };
}
describe('shared tool item details', () => {
  it('deduplicates across panes and reuses a confirmed result after resubscribing', async () => {
    const { client, cache, subscriptions, observation, respond } = await fixture();
    const a = subscriptions.retainDetail('s', 's', 'tool'),
      b = subscriptions.retainDetail('s', 's', 'tool');
    const loads = Promise.all([a.load(), b.load()]);
    await settle();
    expect(client.reads).toHaveLength(1);
    respond(0, detail('tool'));
    await loads;
    a.release();
    expect(cache.get('b', 'tool')).toEqual(detail('tool'));
    b.release();
    observation.release();
    const reopened = subscriptions.retain({ kind: 'session', session_id: 's' });
    await reopened.ready;
    const reader = subscriptions.retainDetail('s', 's', 'tool');
    expect(await reader.load()).toEqual(detail('tool'));
    expect(client.reads).toHaveLength(1);
    reader.release();
    reopened.release();
  });
  it('keeps tool input and result together in one public item detail', async () => {
    const { cache, subscriptions, observation, respond } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool'),
      pending = lease.load();
    await settle();
    respond(0, detail('tool'));
    await pending;
    expect(cache.get('b', 'tool')?.body).toEqual(detail('tool').body);
    lease.release();
    observation.release();
  });
  it('retries a rejected oversized item only on explicit retry', async () => {
    const { client, subscriptions, observation, respond } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool'),
      pending = lease.load();
    const rejected = expect(pending).rejects.toThrow('too large');
    await settle();
    client.reads[0].reject(new Error('too large'));
    await rejected;
    expect(client.reads).toHaveLength(1);
    const retry = lease.load();
    await settle();
    respond(1, detail('tool'));
    await retry;
    lease.release();
    observation.release();
  });
  it('does not retain an in-flight result after its last reader closes', async () => {
    const { cache, subscriptions, observation, respond } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool'),
      pending = lease.load();
    await settle();
    lease.release();
    respond(0, detail('tool'));
    await pending;
    expect(cache.get('b', 'tool')).toBeUndefined();
    observation.release();
  });
  it('discards old instance responses and rereads after reset', async () => {
    const { client, subscriptions, observation, respond } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool'),
      pending = lease.load();
    const rejected = expect(pending).rejects.toThrow('观察或分支已变化');
    await settle();
    subscriptions.reset();
    client.reads[0].reject(new Error('disconnected'));
    await rejected;
    respond(0, detail('tool'));
    expect(client.reads.filter((read) => read.method === 'session/itemDetail')).toHaveLength(1);
    lease.release();
    observation.release();
  });
  it('does not read tool details until requested', async () => {
    const { client, subscriptions, observation } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool');
    expect(client.reads).toEqual([]);
    lease.release();
    observation.release();
  });
});
