import { describe, expect, it } from 'vite-plus/test';
import { Subscriptions } from './subscriptions';
import { Projection } from './state';
import type { RpcClient } from './rpc';
import type { Change, ReadPage, Scope, Snapshot } from './protocol';

class Client {
  connected = true;
  page?: (requestId: string, page: ReadPage) => void;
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
function fixture() {
  const client = new Client();
  const facts = new Projection();
  const subscriptions = new Subscriptions(client as unknown as RpcClient);
  subscriptions.page = (session, page) => facts.page(session, page);
  subscriptions.detailReleased = (range) => facts.releaseDetail(range);
  const observation = subscriptions.retain({ kind: 'session', session_id: 's' });
  const respond = (index: number, item: string) =>
    client.page?.(client.reads[index].params.request_id, {
      kind: 'item_detail',
      range_id: `range-${item}`,
      detail: {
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
      },
    } as ReadPage);
  return { client, facts, subscriptions, observation, respond };
}
async function dispatched() {
  await Promise.resolve();
  await Promise.resolve();
}

describe('shared receipt input reads', () => {
  it('releases a late response after its last reader is released', async () => {
    const { client, facts, subscriptions, observation, respond } = fixture();
    await observation.ready;
    const detail = subscriptions.retainDetail('s', 's', 'in');
    const loaded = detail.load();
    await dispatched();
    detail.release();
    respond(0, 'in');
    await loaded;
    expect(facts.details.has('in')).toBe(false);
    expect(client.reads.some((read) => read.method === 'subscription/releaseRange')).toBe(true);
    observation.release();
  });
  it('preserves shared input facts while another pane still reads them', async () => {
    const { facts, subscriptions, observation, respond } = fixture();
    await observation.ready;
    const first = subscriptions.retainDetail('s', 's', 'in');
    const second = subscriptions.retainDetail('s', 's', 'in');
    const loaded = Promise.all([first.load(), second.load()]);
    await dispatched();
    first.release();
    respond(0, 'in');
    await loaded;
    expect(facts.details.get('in')?.body.kind).toBe('message');
    second.release();
    expect(facts.details.has('in')).toBe(false);
    observation.release();
  });
  it('coalesces identical input reads and skips a body already held by a lease', async () => {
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
    const { client, facts, subscriptions, observation } = fixture();
    await observation.ready;
    const detail = subscriptions.retainDetail('s', 's', 'large');
    const loaded = detail.load();
    const rejected = expect(loaded).rejects.toThrow('too large');
    await dispatched();
    client.page?.(client.reads[0].params.request_id, {
      kind: 'error',
      error: { kind: 'ItemTooLarge', message: 'too large', item_id: 'large' },
    });
    await rejected;
    detail.release();
    expect(facts.details.size).toBe(0);
    observation.release();
  });
});
