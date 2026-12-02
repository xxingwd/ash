import { describe, expect, it, vi } from 'vite-plus/test';
import { HistoryReader } from './history-reader';
import type { HistoryPage, HistoryPosition, ItemOverview, ItemOverviewsParams, TurnView } from './protocol';
import type { SessionDirectory } from './state';
import { RpcError, type RpcClient } from './rpc';
import type { Subscriptions } from './subscriptions';

const page = (ids: string[]): HistoryPage => ({
  range: {
    branch_id: 'b',
    turn_ids: ids,
    visible_cursor: null,
    visible_ends: ids.map(() => null),
    messages_complete: true,
    before: null,
    after: null,
  },
  turns: [],
  items: [],
});
const turnPage = (id: string, has_output = false): HistoryPage => ({
  ...page([id]),
  turns: [
    {
      id,
      session_id: 's',
      branch_id: 'b',
      created_at: '',
      has_output,
      state: {
        kind: 'running',
        execution: 'conversation',
        parent: null,
        started_at: '',
        consumed_through: null,
        usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
      },
    } satisfies TurnView,
  ],
});
function setup(old: string[] = []) {
  let scope: object = {},
    observation = '1',
    branch = 'b',
    recovering = old.length > 0;
  const installed: HistoryPage[] = [];
  const overviews: ItemOverview[][] = [];
  const scoped: HistoryPage[] = [];
  const sessions = new Map([['s', { selected_branch_id: branch }]]);
  const content = {
    turns: new Map(),
    items: new Map(),
    get sessionScope() {
      return scope;
    },
    historyRecovering: () => recovering,
    history: () => old.map((id) => ({ id })),
    installHistory: (value: HistoryPage) => installed.push(value),
    hasHistoryTurn: (id: string) => installed.some((p) => p.range.turn_ids.includes(id)),
    installHistoryTurn: (value: HistoryPage) => scoped.push(value),
    acceptHistoryRecovery: vi.fn(() => {
      recovering = false;
    }),
    finishHistoryRecovery: vi.fn(() => {
      recovering = false;
    }),
    wantsItemOverviews: () => true,
    installItemOverviews: (items: ItemOverview[]) => overviews.push(items),
  };
  const projection = { sessions, content: () => content, existingContent: () => content };
  const calls: {
    position: HistoryPosition;
    limit: number;
    resolve: (page: HistoryPage) => void;
    reject: (error: Error) => void;
  }[] = [];
  const itemCalls: { params: ItemOverviewsParams; resolve: (items: ItemOverview[]) => void }[] = [];
  const client = {
    call: (method: string, params: { position: HistoryPosition; limit: number } | ItemOverviewsParams) =>
      method === 'session/itemOverviews'
        ? new Promise<ItemOverview[]>((resolve) =>
            itemCalls.push({ params: params as ItemOverviewsParams, resolve }),
          )
        : new Promise<HistoryPage>((resolve, reject) => {
            if ('position' in params) calls.push({ ...params, resolve, reject });
          }),
  };
  const publish = vi.fn(),
    report = vi.fn();
  const reader = new HistoryReader(
    projection as unknown as SessionDirectory,
    client as unknown as RpcClient,
    { identity: () => observation, invalidateHistory: () => {} } as unknown as Subscriptions,
    publish,
    report,
  );
  return {
    reader,
    calls,
    installed,
    scoped,
    overviews,
    itemCalls,
    publish,
    report,
    projection: content,
    replaceScope: () => {
      scope = {};
    },
    replaceObservation: () => {
      observation = '2';
    },
    replaceBranch: () => {
      branch = 'other';
      sessions.set('s', { selected_branch_id: branch });
    },
  };
}

describe('history pagination', () => {
  const position = { kind: 'before', turn_id: 't' } as const;

  it('coalesces concurrent page requests and installs the result once', async () => {
    const ctx = setup();
    const first = ctx.reader.loadPage('s', 'b', position);
    const second = ctx.reader.loadPage('s', 'b', position);
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(1));
    expect(ctx.calls[0]).toMatchObject({ position, limit: 5 });
    ctx.calls[0].resolve(page(['earlier']));
    await Promise.all([first, second]);
    expect(ctx.installed).toEqual([page(['earlier'])]);
    expect(ctx.publish).toHaveBeenCalledOnce();
  });

  it.each(['replaceBranch', 'replaceScope', 'replaceObservation'] as const)(
    'rejects a pending page after %s and permits a new request',
    async (replace) => {
      const ctx = setup();
      const pending = ctx.reader.loadPage('s', 'b', position);
      const rejected = Promise.all([
        expect(pending).rejects.toBeInstanceOf(RpcError),
        expect(pending).rejects.toThrow(/变化/),
      ]);
      await vi.waitFor(() => expect(ctx.calls).toHaveLength(1));
      ctx[replace]();
      ctx.calls[0].resolve(page(['stale']));
      await rejected;
      expect(ctx.installed).toEqual([]);
      expect(ctx.publish).not.toHaveBeenCalled();
      const branch = replace === 'replaceBranch' ? 'other' : 'b';
      const retry = ctx.reader.loadPage('s', branch, position);
      await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
      const fresh = page(['fresh']);
      fresh.range.branch_id = branch;
      ctx.calls[1].resolve(fresh);
      await retry;
      expect(ctx.installed).toEqual([fresh]);
    },
  );

  it('rejects a page invalidated in flight and allows a later retry', async () => {
    const ctx = setup();
    const pending = ctx.reader.loadPage('s', 'b', position);
    const rejected = Promise.all([
      expect(pending).rejects.toBeInstanceOf(RpcError),
      expect(pending).rejects.toThrow(/历史已变化/),
    ]);
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(1));
    const refresh = ctx.reader.invalidate('s');
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    ctx.calls[0].resolve(page(['stale']));
    await rejected;
    expect(ctx.installed).toEqual([]);
    ctx.calls[1].resolve(page(['latest']));
    await refresh;
    const retry = ctx.reader.loadPage('s', 'b', position);
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(3));
    ctx.calls[2].resolve(page(['fresh']));
    await retry;
    expect(ctx.installed).toEqual([page(['latest']), page(['fresh'])]);
  });
});

describe('history cutover', () => {
  it('reissues an invalidated latest read without installing the stale page', async () => {
    const ctx = setup();
    const first = ctx.reader.invalidate('s');
    expect(ctx.reader.invalidate('s')).toBe(first);
    ctx.calls[0].resolve(page(['old']));
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    expect(ctx.installed).toEqual([]);
    ctx.calls[1].resolve(page(['new']));
    await first;
    expect(ctx.installed).toEqual([page(['new'])]);
    expect(ctx.reader.loaded('s')).toBe(true);
  });
  const overview = (
    id: string,
    text = id,
    durability: ItemOverview['durability'] = 'temporary',
  ): ItemOverview => ({
    id,
    turn_id: 't',
    position: 1,
    durability,
    body: { kind: 'context', text },
  });
  it('filters a revoked temporary item in an in-flight history page, never a confirmed item', async () => {
    const ctx = setup();
    const pending = ctx.reader.invalidate('s');
    ctx.reader.removeItems('s', 't', ['temp', 'saved']);
    const saved = overview('saved', 'saved', 'confirmed');
    ctx.calls[0].resolve({ ...page(['t']), items: [overview('temp'), saved] });
    await pending;
    expect(ctx.installed[0].items).toEqual([saved]);
  });
  it('coalesces direct reads and does not install a superseded or revoked item', async () => {
    const ctx = setup();
    const initial = ctx.reader.invalidate('s');
    const pending = ctx.reader.invalidateItems('s', 't', ['i', 'revoked']);
    expect(ctx.itemCalls).toHaveLength(0);
    ctx.calls[0].resolve(page(['t']));
    await initial;
    await vi.waitFor(() => expect(ctx.itemCalls).toHaveLength(1));
    expect(ctx.itemCalls[0].params).toEqual({
      observed_session_id: 's',
      session_id: 's',
      branch_id: 'b',
      turn_id: 't',
      item_ids: ['i', 'revoked'],
    });
    expect(ctx.reader.invalidateItems('s', 't', ['i'])).toBe(pending);
    ctx.reader.removeItems('s', 't', ['revoked']);
    ctx.itemCalls[0].resolve([overview('i', 'stale'), overview('revoked')]);
    await vi.waitFor(() => expect(ctx.itemCalls).toHaveLength(2));
    const final = overview('i', 'confirmed', 'confirmed');
    ctx.itemCalls[1].resolve([final]);
    await pending;
    expect(ctx.overviews.flat()).toEqual([final]);
  });
  it('waits for membership, then coalesces in-flight turn hints and reads the final facts', async () => {
    const ctx = setup();
    const initial = ctx.reader.invalidate('s');
    const refreshing = ctx.reader.invalidateTurn('s', 't');
    await Promise.resolve();
    expect(ctx.calls).toHaveLength(1);
    ctx.calls[0].resolve(page(['t']));
    await initial;
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    expect(ctx.calls[1]).toMatchObject({ position: { kind: 'anchor', turn_id: 't' }, limit: 1 });
    expect(ctx.reader.invalidateTurn('s', 't')).toBe(refreshing);
    expect(ctx.reader.invalidateTurn('s', 't')).toBe(refreshing);
    ctx.calls[1].resolve(turnPage('t'));
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(3));
    ctx.calls[2].resolve(turnPage('t', true));
    await refreshing;
    expect(ctx.scoped).toEqual([turnPage('t'), turnPage('t', true)]);
    expect(ctx.installed).toEqual([page(['t'])]);
  });
  it('does not install a turn response superseded by structural history refresh', async () => {
    const ctx = setup();
    const initial = ctx.reader.invalidate('s');
    ctx.calls[0].resolve(page(['t']));
    await initial;
    const refreshing = ctx.reader.invalidateTurn('s', 't');
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    const structural = ctx.reader.invalidate('s');
    ctx.calls[1].resolve(turnPage('t'));
    expect(ctx.calls).toHaveLength(3);
    expect(ctx.calls[2].position).toEqual({ kind: 'latest' });
    expect(ctx.scoped).toEqual([]);
    ctx.calls[2].resolve(page(['t', 'later']));
    await structural;
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(4));
    ctx.calls[3].resolve(turnPage('t', true));
    await refreshing;
    expect(ctx.scoped).toEqual([turnPage('t', true)]);
  });
  it('discards a turn refresh from the old branch', async () => {
    const ctx = setup();
    const initial = ctx.reader.invalidate('s');
    ctx.calls[0].resolve(page(['t']));
    await initial;
    const refreshing = ctx.reader.invalidateTurn('s', 't');
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    ctx.replaceBranch();
    ctx.calls[1].resolve(turnPage('t', true));
    await refreshing;
    expect(ctx.scoped).toEqual([]);
  });
  it.each(['replaceScope', 'replaceObservation', 'replaceBranch'] as const)(
    'discards an obsolete read after %s',
    async (replace) => {
      const ctx = setup();
      const pending = ctx.reader.invalidate('s');
      ctx[replace]();
      ctx.calls[0].resolve(page(['old']));
      await pending;
      expect(ctx.installed).toEqual([]);
      expect(ctx.publish).not.toHaveBeenCalled();
    },
  );
  it('revalidates the retained boundary and preserves the overlapping window', async () => {
    const ctx = setup(['a', 'b', 'c']);
    const pending = ctx.reader.invalidate('s');
    ctx.calls[0].resolve(page(['e', 'f']));
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    expect(ctx.calls[1].position).toEqual({ kind: 'anchor', turn_id: 'c' });
    ctx.calls[1].resolve(page(['c', 'd', 'e']));
    await pending;
    expect(ctx.projection.acceptHistoryRecovery).toHaveBeenCalledOnce();
    expect(ctx.installed).toEqual([page(['c', 'd', 'e']), page(['e', 'f'])]);
  });
  it('reads the old anchor and latest without traversing a disconnected gap', async () => {
    const ctx = setup(['a', 'b']);
    const pending = ctx.reader.invalidate('s');
    const latest = { ...page(['y', 'z']), range: { ...page(['y', 'z']).range, before: 'y' } };
    ctx.calls[0].resolve(latest);
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    expect(ctx.calls[1].position).toEqual({ kind: 'anchor', turn_id: 'b' });
    ctx.calls[1].resolve(page(['b', 'c']));
    await pending;
    expect(ctx.calls).toHaveLength(2);
    expect(ctx.projection.acceptHistoryRecovery).toHaveBeenCalledWith('b');
    expect(ctx.installed).toEqual([page(['b', 'c']), latest]);
    expect(ctx.report).not.toHaveBeenCalled();
  });
  it('discards an obsolete anchor after observation changes', async () => {
    const ctx = setup(['a']);
    const pending = ctx.reader.invalidate('s');
    ctx.calls[0].resolve(page(['z']));
    await vi.waitFor(() => expect(ctx.calls).toHaveLength(2));
    ctx.replaceObservation();
    ctx.calls[1].resolve(page(['a']));
    await pending;
    expect(ctx.installed).toEqual([]);
    expect(ctx.projection.acceptHistoryRecovery).not.toHaveBeenCalled();
  });
  it('exposes a current read failure and permits explicit retry', async () => {
    const ctx = setup();
    const pending = ctx.reader.invalidate('s');
    ctx.calls[0].reject(new Error('network'));
    await pending;
    expect(ctx.reader.error('s')?.message).toBe('network');
    const retry = ctx.reader.invalidate('s');
    ctx.calls[1].resolve(page([]));
    await retry;
    expect(ctx.reader.error('s')).toBeUndefined();
  });
});
