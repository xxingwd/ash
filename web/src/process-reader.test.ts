import { describe, expect, it, vi } from 'vite-plus/test';
import { Subscriptions } from './subscriptions';
import { readerMetadata } from './reader-test-metadata';
import { SessionDirectory } from './state';
import type { RpcClient } from './rpc';
import type { TimelinePage, ItemOverview } from './protocol';

function fixture() {
  const reads: { method: string; params: unknown; resolve: (page: TimelinePage) => void }[] = [];
  const client = {
    connected: true,
    subscribe: async () => 'observation',
    unsubscribe: async () => {},
    call: (method: string, params: Record<string, string>) =>
      readerMetadata(method, params) ??
      new Promise<TimelinePage>((resolve) => reads.push({ method, params, resolve })),
  };
  const owner = new Subscriptions(client as unknown as RpcClient);
  const directory = new SessionDirectory();
  const facts = directory.content('reader');
  let branch = 'branch';
  owner.selectedBranch = () => branch;
  owner.processVersion = (session, turn) => directory.content(session).timelineVersions.get(turn) ?? 0;
  owner.processStamp = () => facts.processStamp();
  owner.timelinePage = (session, target, page, stamp) =>
    directory.content(session).installTimeline(target, page, stamp);
  const observation = owner.retain({ kind: 'session', session_id: 'reader' });
  const item = (text: string): ItemOverview => ({
    id: 'item',
    turn_id: 'turn',
    position: 0,
    durability: 'temporary',
    body: { kind: 'reasoning', text, elapsed_seconds: 0, finished: false },
  });
  const page = (text: string): TimelinePage => ({
    range: { session_id: 'owner', turn_id: 'turn', start: 0, end: 1, before: null, after: null },
    rows: [{ kind: 'item', item: item(text) }],
  });
  return {
    owner,
    facts,
    directory,
    observation,
    reads,
    item,
    page,
    setBranch: (value: string) => {
      branch = value;
    },
  };
}
describe('direct process reads', () => {
  it('coalesces demand and retries an invalidated in-flight page before installation', async () => {
    const { owner, facts, directory, observation, reads, page } = fixture();
    await observation.ready;
    const first = owner.timeline('reader', 'owner', 'turn', { kind: 'latest' });
    const second = owner.timeline('reader', 'owner', 'turn', { kind: 'latest' });
    expect(reads).toHaveLength(1);
    expect(reads[0].params).toEqual({
      observed_session_id: 'reader',
      session_id: 'owner',
      branch_id: 'branch',
      turn_id: 'turn',
      position: { kind: 'latest' },
    });
    directory.apply({ kind: 'timeline_changed', session_id: 'owner', turn_id: 'turn' });
    reads[0].resolve(page('old'));
    await vi.waitFor(() => expect(reads).toHaveLength(2));
    expect(facts.items.size).toBe(0);
    reads[1].resolve(page('new'));
    await Promise.all([first, second]);
    expect(facts.items.get('item')?.body).toMatchObject({ text: 'new' });
    observation.release();
  });
  it('retains a newer live preview received while the page is in flight', async () => {
    const { owner, facts, observation, reads, page, item } = fixture();
    await observation.ready;
    facts.reader().use(['turn']);
    facts.installItemOverviews([item('before')]);
    const request = owner.timeline('reader', 'owner', 'turn', { kind: 'latest' });
    facts.installItemOverviews([item('new')]);
    reads[0].resolve(page('old'));
    await request;
    expect(facts.items.get('item')?.body).toMatchObject({ text: 'new' });
    observation.release();
  });
  it('does not install a page after its last reader closes', async () => {
    const { owner, facts, observation, reads, page } = fixture();
    await observation.ready;
    let open = true;
    const request = owner.timeline('reader', 'owner', 'turn', { kind: 'latest' }, () => open);
    open = false;
    reads[0].resolve(page('old'));
    await request;
    expect(facts.items.size).toBe(0);
    observation.release();
  });
  it('discards an old selected branch', async () => {
    const { owner, facts, observation, reads, page, setBranch } = fixture();
    await observation.ready;
    const request = owner.timeline('reader', 'owner', 'turn', { kind: 'latest' });
    const rejected = expect(request).rejects.toThrow('观察或分支已变化');
    setBranch('other');
    reads[0].resolve(page('old'));
    await rejected;
    expect(facts.items.size).toBe(0);
    observation.release();
  });
  it('ignores updates for unrelated unretained turns', () => {
    const { facts, item } = fixture();
    facts.installItemOverviews([item('ignored')]);
    expect(facts.items.size).toBe(0);
  });
});
