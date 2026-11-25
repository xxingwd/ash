import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { createRoot, createSignal } from 'solid-js';
import { createDebugReader } from './debug-reader';
import { createDebugState, debugTurnMetadata } from './debug-state';
import type { DebugTurnPage, Session, TurnView } from './protocol';
import { rpc } from './rpc';
import { agents, facts } from './store';
import { subscriptions } from './subscriptions';

// Exercise effects with Solid's browser runtime, without mounting a DOM.
vi.mock('solid-js', () => vi.importActual('solid-js/dist/solid.js'));
vi.mock('./rpc', () => ({
  rpc: {
    connected: true,
    instanceId: 'debug-test',
    subscribe: vi.fn(),
    unsubscribe: vi.fn().mockResolvedValue(undefined),
    call: vi.fn(),
  },
  RpcError: class extends Error {},
}));
const sessionRows = vi.hoisted(() => new Map<string, Session>());
vi.mock('./store', async () => {
  const { createSignal } = await import('solid-js');
  const [version, publish] = createSignal(0);
  return {
    agents: { version, publish: () => publish((value) => value + 1) },
    facts: { sessions: sessionRows, turns: new Map(), reader: () => ({ use: vi.fn(), release: vi.fn() }) },
  };
});

let dispose: (() => void) | undefined;
beforeEach(() => {
  vi.clearAllMocks();
  sessionRows.set('s', {
    id: 's',
    project_id: 'p',
    workspace_id: 'p',
    parent_id: null,
    root_id: 's',
    selected_branch_id: 'b',
    name: 'Session',
    title: null,
    model: 'fixture',
    profile: null,
    archived: false,
    revision: '0',
    origin: null,
    created_at: '',
    updated_at: '',
    active_turn_id: null,
    active_started_at: null,
    last_result: null,
    queued: 0,
    dispatch_enabled: true,
    bot_enabled: null,
    stopping: false,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    current_step: null,
  });
  vi.spyOn(subscriptions, 'debugTurns').mockResolvedValue({
    kind: 'debug_turns',
    page: { branch_id: null, turns: [], before: null },
  });
});
afterEach(() => {
  dispose?.();
  dispose = undefined;
  subscriptions.reset();
  sessionRows.clear();
  facts.turns.clear();
});

function reader() {
  return createRoot((cleanup) => {
    dispose = cleanup;
    const [active, setActive] = createSignal(true);
    const state = createDebugState();
    const result = createDebugReader({
      sessionId: 's',
      get active() {
        return active();
      },
      state,
    });
    return { ...result, setActive, state };
  });
}

function page(ids: string[], before: string | null): { kind: 'debug_turns'; page: DebugTurnPage } {
  return {
    kind: 'debug_turns',
    page: {
      branch_id: null,
      turns: ids.map((id) => ({
        turn: {
          id,
          session_id: 's',
          branch_id: 'b',
          created_at: id,
          state: { kind: 'pending', first_item: `item-${id}` },
          has_output: false,
        },
        stats: { coverage: 'complete', tool_calls: 0, edited_files: 0 },
        input: null,
        visible_end: null,
        item_count: 1,
      })),
      before,
    },
  };
}

describe('debug reader recovery', () => {
  it('bridges a refresh gap in server order and retains the oldest loaded cursor', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('pages');
    vi.mocked(subscriptions.debugTurns)
      .mockResolvedValueOnce(page(['b', 'z'], 'z'))
      .mockResolvedValueOnce(page(['a', 'y'], 'y'))
      .mockResolvedValueOnce(page(['d', 'c'], 'c'))
      .mockResolvedValueOnce(page(['x', 'b'], 'b'));
    const view = reader();
    await vi.waitFor(() => expect(view.index()?.before).toBe('z'));
    await view.load('older');
    view.state.expand('turn:z', true);
    view.state.position.top = 123;
    await view.load('latest');
    expect(subscriptions.debugTurns).toHaveBeenLastCalledWith('s', null, 'c');
    expect([...view.index()!.entries.keys()]).toEqual(['d', 'c', 'x', 'b', 'z', 'a', 'y']);
    expect(view.index()?.before).toBe('y');
    expect(view.state.isExpanded('turn:z')).toBe(true);
    expect(view.state.position.top).toBe(123);
  });

  it('keeps the old index and cursor if a refresh bridge fails, and retries', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('bridge-error');
    vi.mocked(subscriptions.debugTurns)
      .mockResolvedValueOnce(page(['b'], null))
      .mockResolvedValueOnce(page(['d'], 'd'))
      .mockRejectedValueOnce(new Error('bridge failed'))
      .mockResolvedValueOnce(page(['d'], 'd'))
      .mockResolvedValueOnce(page(['c', 'b'], null));
    const view = reader();
    await vi.waitFor(() => expect(view.index()?.entries.has('b')).toBe(true));
    await view.load('latest');
    expect(view.request()).toMatchObject({ kind: 'failed', position: 'latest' });
    expect([...view.index()!.entries.keys()]).toEqual(['b']);
    expect(view.index()?.before).toBeNull();
    view.retry();
    await vi.waitFor(() => expect(view.request().kind).toBe('idle'));
    expect([...view.index()!.entries.keys()]).toEqual(['d', 'c', 'b']);
    expect(view.index()?.before).toBeNull();
  });

  it('replaces a disconnected old range only after reaching the new end', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('disconnected');
    vi.mocked(subscriptions.debugTurns)
      .mockResolvedValueOnce(page(['old'], 'old'))
      .mockResolvedValueOnce(page(['new'], 'new'))
      .mockResolvedValueOnce(page(['tail'], null));
    const view = reader();
    await vi.waitFor(() => expect(view.index()?.entries.has('old')).toBe(true));
    await view.load('latest');
    expect([...view.index()!.entries.keys()]).toEqual(['new', 'tail']);
    expect(view.index()?.before).toBeNull();
  });

  it('discards a late bridge response after switching scope', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('bridge-scope');
    let respond!: (value: ReturnType<typeof page>) => void;
    vi.mocked(subscriptions.debugTurns)
      .mockResolvedValueOnce(page(['old'], null))
      .mockResolvedValueOnce(page(['new'], 'new'))
      .mockReturnValueOnce(new Promise((resolve) => (respond = resolve)))
      .mockResolvedValueOnce({
        ...page(['branch'], null),
        page: { ...page(['branch'], null).page, branch_id: 'b' },
      });
    const view = reader();
    await vi.waitFor(() => expect(view.index()?.entries.has('old')).toBe(true));
    const refresh = view.load('latest');
    await vi.waitFor(() => expect(subscriptions.debugTurns).toHaveBeenCalledTimes(3));
    view.state.scope[1]('branch');
    await vi.waitFor(() => expect(view.index()?.branchId).toBe('b'));
    respond(page(['old'], null));
    await refresh;
    expect([...view.index()!.entries.keys()]).toEqual(['branch']);
  });

  it('refreshes a withdrawn Turn even when the live projection still has its pending state', async () => {
    const pending = page(['queued'], null);
    const initial = pending.page.turns[0];
    const withdrawn: TurnView = {
      ...initial.turn,
      state: { kind: 'withdrawn', first_item: 'item-queued', at: 'withdrawn-at' },
    };
    facts.turns.set('queued', initial.turn);
    vi.mocked(rpc.subscribe).mockResolvedValue('withdrawal');
    vi.mocked(subscriptions.debugTurns)
      .mockResolvedValueOnce(pending)
      .mockResolvedValueOnce({
        ...pending,
        page: { ...pending.page, turns: [{ ...initial, turn: withdrawn }] },
      });
    const view = reader();
    const shown = () => debugTurnMetadata(facts.turns.get('queued'), view.index()!.entries.get('queued')!);
    await vi.waitFor(() => expect(view.index()?.entries.has('queued')).toBe(true));
    expect(shown().turn?.state.kind).toBe('pending');

    await view.load('latest');

    expect(shown().turn?.state).toEqual(withdrawn.state);
    expect(facts.turns.get('queued')?.state.kind).toBe('pending');
  });

  it('keeps live execution state over delayed fixed pages without replacing scoped metadata', async () => {
    const fixed = page(['turn'], null);
    const entry = fixed.page.turns[0];
    entry.visible_end = { kind: 'through_item', turn_id: 'turn', item_id: 'item-turn' };
    entry.stats = { coverage: 'loaded', tool_calls: 1, edited_files: 0 };
    const running = {
      ...entry.turn,
      has_output: true,
      stats: { coverage: 'complete', tool_calls: 5, edited_files: 2 },
      state: {
        kind: 'running',
        execution: 'conversation',
        parent: null,
        started_at: 'started',
        usage: { input_tokens: 3, output_tokens: 2, generation_ms: 5 },
        consumed_through: null,
      },
    } satisfies TurnView;
    const finished: TurnView = {
      ...running,
      state: {
        ...running.state,
        kind: 'finished',
        finished_at: 'finished',
        result: { kind: 'yielded' },
      },
    };
    const runningPage = {
      ...fixed,
      page: { ...fixed.page, turns: [{ ...entry, turn: { ...entry.turn, state: running.state } }] },
    };
    let respond!: (value: typeof fixed) => void;
    vi.mocked(rpc.subscribe).mockResolvedValue('live-execution');
    vi.mocked(subscriptions.debugTurns)
      .mockResolvedValueOnce(fixed)
      .mockReturnValueOnce(new Promise((resolve) => (respond = resolve)));
    const view = reader();
    const shown = () => debugTurnMetadata(facts.turns.get('turn'), view.index()!.entries.get('turn')!);
    await vi.waitFor(() => expect(view.index()?.entries.has('turn')).toBe(true));
    const refresh = view.load('latest');
    await vi.waitFor(() => expect(subscriptions.debugTurns).toHaveBeenCalledTimes(2));
    facts.turns.set('turn', running);
    expect(shown().turn.state).toBe(running.state);
    facts.turns.set('turn', finished);
    respond(runningPage);
    await refresh;

    expect(shown()).toEqual({
      turn: { ...entry.turn, state: finished.state },
      stats: entry.stats,
      visible_end: entry.visible_end,
      item_count: entry.item_count,
    });
    expect(facts.turns.get('turn')).toBe(finished);
  });

  it('uses stats from the requested debug scope without changing the canonical partial turn', async () => {
    const partial: TurnView = {
      id: 'turn',
      session_id: 's',
      branch_id: 'b',
      created_at: '',
      state: {
        kind: 'finished',
        execution: 'conversation',
        parent: null,
        started_at: '',
        finished_at: '',
        result: { kind: 'yielded' },
        usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
        consumed_through: null,
      },
      has_output: true,
    };
    const full = { ...partial };
    const stats = { coverage: 'complete' as const, tool_calls: 120, edited_files: 0 };
    facts.turns.set(partial.id, partial);
    vi.mocked(rpc.subscribe).mockResolvedValue('scope-stats');
    vi.mocked(subscriptions.debugTurns).mockResolvedValueOnce({
      kind: 'debug_turns',
      page: {
        branch_id: null,
        turns: [{ turn: full, stats, input: null, visible_end: null, item_count: 148 }],
        before: null,
      },
    });
    const view = reader();
    await vi.waitFor(() => expect(view.index()?.entries.has('turn')).toBe(true));
    const entry = view.index()!.entries.get('turn')!;
    expect(debugTurnMetadata(facts.turns.get('turn'), entry).stats).toEqual(stats);
    expect(facts.turns.get('turn')).toBe(partial);
    expect(facts.turns.get('turn')).not.toHaveProperty('stats');
    expect(facts.turns.get('turn')?.has_output).toBe(true);
  });
  it('detects revision changes without depending on the submission timestamp', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('revision');
    const view = reader();
    await vi.waitFor(() => expect(view.index()?.revision).toBe('0'));
    expect(view.changed()).toBe(false);

    const session = sessionRows.get('s')!;
    sessionRows.set('s', { ...session, revision: '1' });
    agents.publish();
    expect(view.changed()).toBe(true);
    await view.load('latest');
    expect(view.index()?.revision).toBe('1');
    expect(view.changed()).toBe(false);

    sessionRows.set('s', {
      ...sessionRows.get('s')!,
      updated_at: '2026-11-04T00:00:00.000000000Z',
    });
    agents.publish();
    expect(view.changed()).toBe(false);
    expect(subscriptions.debugTurns).toHaveBeenCalledTimes(2);
  });

  it('retries a failed observation on the same connection before loading the index', async () => {
    vi.mocked(rpc.subscribe)
      .mockRejectedValueOnce(new Error('Subscription failed'))
      .mockResolvedValueOnce('retry');
    const view = reader();
    await vi.waitFor(() =>
      expect(view.request()).toMatchObject({ kind: 'failed', error: 'Error: Subscription failed' }),
    );
    expect(subscriptions.debugTurns).not.toHaveBeenCalled();
    view.retry();
    view.retry();
    await vi.waitFor(() => expect(view.index()?.observation).toContain('/retry'));
    expect(rpc.subscribe).toHaveBeenCalledTimes(2);
    expect(subscriptions.debugTurns).toHaveBeenCalledTimes(1);
    expect(view.request()).toEqual({ kind: 'idle' });
  });

  it('refresh also reestablishes an observation after failure', async () => {
    vi.mocked(rpc.subscribe)
      .mockRejectedValueOnce(new Error('Subscription failed'))
      .mockResolvedValueOnce('refresh');
    const view = reader();
    await vi.waitFor(() => expect(view.request().kind).toBe('failed'));
    await view.load('latest');
    await vi.waitFor(() => expect(view.index()?.observation).toContain('/refresh'));
    expect(rpc.subscribe).toHaveBeenCalledTimes(2);
  });

  it('retries an index failure without creating another observation', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('index');
    vi.mocked(subscriptions.debugTurns)
      .mockRejectedValueOnce(new Error('Index failed'))
      .mockResolvedValueOnce({ kind: 'debug_turns', page: { branch_id: null, turns: [], before: null } });
    const view = reader();
    await vi.waitFor(() =>
      expect(view.request()).toMatchObject({ kind: 'failed', error: 'Error: Index failed' }),
    );
    view.retry();
    await vi.waitFor(() => expect(view.request()).toEqual({ kind: 'idle' }));
    expect(rpc.subscribe).toHaveBeenCalledTimes(1);
    expect(subscriptions.debugTurns).toHaveBeenCalledTimes(2);
  });

  it('does not apply an older all-branches response after switching to the selected branch', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('scope');
    let respond!: (value: Awaited<ReturnType<typeof subscriptions.debugTurns>>) => void;
    vi.mocked(subscriptions.debugTurns)
      .mockReturnValueOnce(
        new Promise((resolve) => {
          respond = resolve;
        }),
      )
      .mockResolvedValueOnce({ kind: 'debug_turns', page: { branch_id: 'b', turns: [], before: null } });
    const view = reader();
    await vi.waitFor(() => expect(subscriptions.debugTurns).toHaveBeenCalledTimes(1));
    view.state.scope[1]('branch');
    await vi.waitFor(() => expect(view.index()?.branchId).toBe('b'));
    respond({ kind: 'debug_turns', page: { branch_id: null, turns: [], before: 'old' } });
    await Promise.resolve();
    expect(view.index()?.branchId).toBe('b');
    expect(view.index()?.before).toBeNull();
    expect(subscriptions.debugTurns).toHaveBeenLastCalledWith('s', 'b', null);
  });

  it('does not apply a late observation error after the panel is deactivated', async () => {
    let reject!: (error: Error) => void;
    vi.mocked(rpc.subscribe).mockReturnValueOnce(
      new Promise((_, fail) => {
        reject = fail;
      }),
    );
    const view = reader();
    view.setActive(false);
    reject(new Error('Late subscription failure'));
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(view.request()).toEqual({ kind: 'idle' });
    expect(subscriptions.debugTurns).not.toHaveBeenCalled();
  });
});
