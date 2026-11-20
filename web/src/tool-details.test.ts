import { describe, expect, it } from 'vite-plus/test';
import { Projection } from './state';
import { Subscriptions } from './subscriptions';
import type { RpcClient } from './rpc';
import type { Change, ItemDetail, ReadPage, Scope, Snapshot } from './protocol';

class Client {
  connected = true;
  page?: (id: string, page: ReadPage) => void;
  reads: { method: string; params: Record<string, string> }[] = [];
  async subscribe(
    _scope: Scope,
    _snapshot: (value: Snapshot) => void,
    _change: (value: Change) => void,
    page: (id: string, value: ReadPage) => void,
  ) {
    this.page = page;
    return 'observation';
  }
  async unsubscribe() {}
  async call(method: string, params: Record<string, string>) {
    this.reads.push({ method, params });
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
    facts = new Projection(),
    subscriptions = new Subscriptions(client as unknown as RpcClient);
  subscriptions.page = (session, page) => facts.page(session, page);
  subscriptions.detailReleased = (range) => facts.releaseDetail(range);
  const observation = subscriptions.retain({ kind: 'session', session_id: 's' });
  await observation.ready;
  const respond = (index: number, value: ItemDetail) =>
    client.page?.(client.reads[index].params.request_id, {
      kind: 'item_detail',
      range_id: `lease-${index}`,
      detail: value,
    });
  return { client, facts, subscriptions, observation, respond };
}
describe('shared tool item details', () => {
  it('deduplicates in-flight reads and holds the result until the last pane releases', async () => {
    const { client, facts, subscriptions, observation, respond } = await fixture();
    const a = subscriptions.retainDetail('s', 's', 'tool'),
      b = subscriptions.retainDetail('s', 's', 'tool');
    const loads = Promise.all([a.load(), b.load()]);
    await settle();
    expect(client.reads).toHaveLength(1);
    respond(0, detail('tool'));
    await loads;
    a.release();
    expect(facts.details.get('tool')).toEqual(detail('tool'));
    b.release();
    expect(facts.details.has('tool')).toBe(false);
    observation.release();
  });
  it('keeps tool input and result together in one public item detail', async () => {
    const { facts, subscriptions, observation, respond } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool'),
      pending = lease.load();
    await settle();
    respond(0, detail('tool'));
    await pending;
    expect(facts.details.get('tool')?.body).toEqual(detail('tool').body);
    lease.release();
    observation.release();
  });
  it('retries a rejected oversized item only on explicit retry', async () => {
    const { client, subscriptions, observation, respond } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool'),
      pending = lease.load();
    const rejected = expect(pending).rejects.toThrow('too large');
    await settle();
    client.page?.(client.reads[0].params.request_id, {
      kind: 'error',
      error: { kind: 'ItemTooLarge', message: 'too large', item_id: 'tool' },
    });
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
    const { facts, subscriptions, observation, respond } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool'),
      pending = lease.load();
    await settle();
    lease.release();
    respond(0, detail('tool'));
    await pending;
    expect(facts.details.has('tool')).toBe(false);
    observation.release();
  });
  it('discards old instance responses and rereads after reset', async () => {
    const { client, subscriptions, observation, respond } = await fixture();
    const lease = subscriptions.retainDetail('s', 's', 'tool'),
      pending = lease.load();
    const rejected = expect(pending).rejects.toThrow();
    await settle();
    subscriptions.reset();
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
