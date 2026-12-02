import { describe, expect, it } from 'vite-plus/test';
import { Subscriptions } from './subscriptions';
import { readerMetadata } from './reader-test-metadata';
import type { RpcClient } from './rpc';
import type { Scope } from './protocol';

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
function fixture() {
  const client = new Client();
  const subscriptions = new Subscriptions(client as unknown as RpcClient);
  subscriptions.selectedBranch = () => 'b';
  const cache = subscriptions.directory.content('s').details;
  const observation = subscriptions.retain({ kind: 'session', session_id: 's' });
  const respond = (index: number, item: string) =>
    client.reads[index].resolve({
      id: item,
      turn_id: 'turn',
      position: 0,
      durability: 'confirmed',
      body: {
        kind: 'message',
        source: { kind: 'user' },
        content: [{ kind: 'text', text: 'input', truncated: false }],
        submission: null,
        reply_to: null,
      },
    });
  return { client, cache, subscriptions, observation, respond };
}
async function dispatched() {
  await Promise.resolve();
  await Promise.resolve();
}

describe('shared receipt input reads', () => {
  it('releases a late response after its last reader is released', async () => {
    const { client, cache, subscriptions, observation, respond } = fixture();
    await observation.ready;
    const detail = subscriptions.retainDetail('s', 's', 'in');
    const loaded = detail.load();
    await dispatched();
    detail.release();
    respond(0, 'in');
    await loaded;
    expect(cache.get('b', 'in')).toBeUndefined();
    expect(client.reads.some((read) => read.method === 'subscription/releaseRange')).toBe(false);
    observation.release();
  });
  it('preserves shared input facts while another pane still reads them', async () => {
    const { cache, subscriptions, observation, respond } = fixture();
    await observation.ready;
    const first = subscriptions.retainDetail('s', 's', 'in');
    const second = subscriptions.retainDetail('s', 's', 'in');
    const loaded = Promise.all([first.load(), second.load()]);
    await dispatched();
    first.release();
    respond(0, 'in');
    await loaded;
    expect(cache.get('b', 'in')?.body.kind).toBe('message');
    second.release();
    expect(cache.get('b', 'in')?.body.kind).toBe('message');
    observation.release();
  });
  it('coalesces identical input reads and skips a body already in the cache', async () => {
    const { client, subscriptions, observation, respond } = fixture();
    await observation.ready;
    const first = subscriptions.retainDetail('s', 's', 'a');
    const second = subscriptions.retainDetail('s', 's', 'a');
    const loaded = Promise.all([first.load(), second.load()]);
    await dispatched();
    respond(0, 'a');
    await loaded;
    await second.load();
    expect(client.reads.filter((read) => read.method === 'session/itemDetail')).toHaveLength(1);
    first.release();
    second.release();
    observation.release();
  });
  it('reports an oversized item without retaining an orphaned body', async () => {
    const { client, cache, subscriptions, observation } = fixture();
    await observation.ready;
    const detail = subscriptions.retainDetail('s', 's', 'large');
    const loaded = detail.load();
    const rejected = expect(loaded).rejects.toThrow('too large');
    await dispatched();
    client.reads[0].reject(new Error('too large'));
    await rejected;
    detail.release();
    expect(cache.get('b', 'large')).toBeUndefined();
    observation.release();
  });
});
