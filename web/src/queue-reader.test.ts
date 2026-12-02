import { describe, expect, it, vi } from 'vite-plus/test';
import { QueueReader } from './queue-reader';
import type { QueuePage } from './protocol';
import type { SessionDirectory } from './state';
import type { RpcClient } from './rpc';
import type { Subscriptions } from './subscriptions';

const page = (after: string | null): QueuePage => ({
  branch_id: 'b',
  after,
  next: null,
  turns: [],
  items: [],
});
function setup() {
  let scope: object | undefined = {},
    branch = 'b',
    next: string | null = '20',
    cursors: (string | null)[] = [null, '20'],
    observation: string | undefined = 'obs';
  const sessions = new Map([['s', { selected_branch_id: branch }]]);
  const installed: QueuePage[][] = [];
  const content = {
    get sessionScope() {
      return scope;
    },
    queueCursors: () => cursors,
    queueNext: () => next,
    installQueuePages: (pages: QueuePage[]) => installed.push(pages),
  };
  const projection = { sessions, content: () => content, existingContent: () => content };
  const calls: {
    params: { session_id: string; branch_id: string; after: string | null };
    resolve: (page: QueuePage) => void;
    reject: (error: Error) => void;
  }[] = [];
  const client = {
    call: (_: string, params: (typeof calls)[number]['params']) =>
      new Promise<QueuePage>((resolve, reject) => calls.push({ params, resolve, reject })),
  };
  const observations = { identity: () => observation };
  const publish = vi.fn();
  const reader = new QueueReader(
    projection as unknown as SessionDirectory,
    client as unknown as RpcClient,
    observations as unknown as Subscriptions,
    publish,
  );
  return {
    reader,
    calls,
    installed,
    publish,
    setScope: (value: object | undefined) => {
      scope = value;
    },
    setBranch: (value: string) => {
      branch = value;
      sessions.set('s', { selected_branch_id: branch });
    },
    setCursors: (value: (string | null)[]) => {
      cursors = value;
    },
    setNext: (value: string | null) => {
      next = value;
    },
    setObservation: (value: string | undefined) => {
      observation = value;
    },
  };
}

describe('direct queue reads', () => {
  it('loads the first page from a cold scope and repeats it if invalidated while reading', async () => {
    const { reader, calls, installed, setCursors } = setup();
    setCursors([]);
    const first = reader.invalidate('s');
    expect(calls.map((call) => call.params.after)).toEqual([null]);
    expect(reader.invalidate('s')).toBe(first);
    calls[0].resolve({ ...page(null), next: 'discarded' });
    await vi.waitFor(() => expect(calls.map((call) => call.params.after)).toEqual([null, null]));
    expect(installed).toEqual([]);
    calls[1].resolve(page(null));
    await first;
    expect(installed).toEqual([[page(null)]]);
  });
  it('refreshes every loaded cursor atomically without queue leases', async () => {
    const { reader, calls, installed, publish } = setup();
    const refresh = reader.invalidate('s');
    expect(calls.map((call) => call.params)).toEqual([
      { session_id: 's', branch_id: 'b', after: null },
      { session_id: 's', branch_id: 'b', after: '20' },
    ]);
    calls[1].resolve(page('20'));
    await Promise.resolve();
    expect(installed).toEqual([]);
    calls[0].resolve(page(null));
    await refresh;
    expect(installed).toEqual([[page(null), page('20')]]);
    expect(publish).toHaveBeenCalledTimes(1);
  });
  it('coalesces invalidations and discards the invalidated batch before reloading', async () => {
    const { reader, calls, installed } = setup();
    const first = reader.invalidate('s');
    const second = reader.invalidate('s');
    expect(first).toBe(second);
    calls[0].resolve(page(null));
    calls[1].resolve(page('20'));
    await vi.waitFor(() => expect(calls).toHaveLength(4));
    expect(installed).toEqual([]);
    calls[2].resolve(page(null));
    calls[3].resolve(page('20'));
    await first;
    expect(installed).toEqual([[page(null), page('20')]]);
  });
  it('retries after an invalidated refresh fails instead of losing the newer invalidation', async () => {
    const { reader, calls, installed } = setup();
    const refresh = reader.invalidate('s');
    expect(reader.invalidate('s')).toBe(refresh);
    calls[0].reject(new Error('obsolete error'));
    calls[1].resolve(page('20'));
    await vi.waitFor(() => expect(calls).toHaveLength(4));
    calls[2].resolve(page(null));
    calls[3].resolve(page('20'));
    await refresh;
    expect(installed).toEqual([[page(null), page('20')]]);
  });
  it.each(['branch', 'scope', 'observation', 'invalidation'] as const)(
    'discards a late page after %s changes',
    async (reason) => {
      const ctx = setup();
      const load = ctx.reader.load('s', 'b');
      await vi.waitFor(() => expect(ctx.calls).toHaveLength(1));
      if (reason === 'branch') ctx.setBranch('new');
      if (reason === 'scope') ctx.setScope({});
      if (reason === 'observation') ctx.setObservation('other');
      let refresh: Promise<void> | undefined;
      if (reason === 'invalidation') refresh = ctx.reader.invalidate('s');
      ctx.calls[0].resolve(page('20'));
      await load;
      expect(ctx.installed).toEqual([]);
      if (refresh) {
        ctx.calls[1].resolve(page(null));
        ctx.calls[2].resolve(page('20'));
        await refresh;
      }
    },
  );
  it('starts a new scope refresh without waiting for an obsolete scope', async () => {
    const ctx = setup();
    const old = ctx.reader.invalidate('s');
    ctx.setScope({});
    const current = ctx.reader.invalidate('s');
    expect(ctx.calls).toHaveLength(4);
    ctx.calls[2].resolve(page(null));
    ctx.calls[3].resolve(page('20'));
    await current;
    ctx.calls[0].resolve(page(null));
    ctx.calls[1].resolve(page('20'));
    await old;
    expect(ctx.installed).toEqual([[page(null), page('20')]]);
  });
  it('recomputes the cursor after refresh before loading more', async () => {
    const ctx = setup();
    const refresh = ctx.reader.invalidate('s');
    const load = ctx.reader.load('s', 'b');
    ctx.setNext('40');
    ctx.calls[0].resolve(page(null));
    ctx.calls[1].resolve(page('20'));
    await refresh;
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(3));
    expect(ctx.calls[2].params.after).toBe('40');
    ctx.calls[2].resolve(page('40'));
    await load;
  });
  it('does not share a pending page across replaced scopes', async () => {
    const ctx = setup();
    const old = ctx.reader.load('s', 'b');
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(1));
    ctx.setScope({});
    const current = ctx.reader.load('s', 'b');
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    ctx.calls[1].resolve(page('20'));
    await current;
    ctx.calls[0].resolve(page('20'));
    await old;
    expect(ctx.installed).toEqual([[page('20')]]);
  });
  it('rejects wrong cursor responses', async () => {
    const ctx = setup();
    const load = ctx.reader.load('s', 'b');
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(1));
    ctx.calls[0].resolve(page(null));
    await expect(load).rejects.toThrow('队列响应范围错误');
    expect(ctx.installed).toEqual([]);
  });
});
