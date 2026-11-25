import { describe, it, expect, vi } from 'vite-plus/test';
import { Projection } from './state';
import { restoreHistory } from './history-reconnect';
import type {
  ItemDetail,
  ItemOverview,
  ReadPage,
  Session,
  Snapshot,
  TurnHistoryRange,
  TurnStats,
  TurnView,
} from './protocol';

const usage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
const session = (id = 's', branch = 'b'): Session => ({
  id,
  project_id: 'project',
  workspace_id: 'workspace',
  parent_id: null,
  root_id: id,
  selected_branch_id: branch,
  name: id,
  title: null,
  model: '',
  profile: null,
  archived: false,
  revision: '1',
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
  usage,
  current_step: null,
});
const turn = (id: string, parent: string | null = null, branch = 'b', owner = 's'): TurnView => ({
  id,
  session_id: owner,
  branch_id: branch,
  created_at: id,
  state: {
    kind: 'finished',
    execution: 'conversation',
    parent: parent ? { kind: 'end_of_turn', turn_id: parent } : null,
    started_at: '',
    finished_at: '',
    result: { kind: 'yielded' },
    usage,
    consumed_through: null,
  },
  has_output: false,
});
const pending = (id: string, branch = 'b', owner = 's'): TurnView => ({
  ...turn(id, null, branch, owner),
  state: { kind: 'pending', first_item: `i-${id}` },
});
const item = (id: string, turnId = 't', position = 0): ItemOverview => ({
  id,
  turn_id: turnId,
  position,
  durability: 'confirmed',
  body: { kind: 'context', text: id },
});
const submitted = (id: string, order: string): ItemOverview => ({
  ...item(`i-${id}`, id),
  body: {
    kind: 'message',
    source: { kind: 'user' },
    content: [{ kind: 'text', text: 'same', truncated: false }],
    submission: { original_branch_id: 'b', original_mode: 'followup', queue_order: order, created_at: '' },
    reply_to: null,
    has_detail: false,
  },
});
const detail = (id = 'i', turnId = 't', text = 'a😀'): ItemDetail => ({
  id,
  turn_id: turnId,
  position: 0,
  durability: 'confirmed',
  body: {
    kind: 'message',
    source: { kind: 'assistant' },
    content: [{ kind: 'text', text, truncated: false }],
    submission: null,
    reply_to: null,
  },
});
const range = (id: string, turns: TurnView[], branch = 'b'): TurnHistoryRange => ({
  range_id: id,
  branch_id: branch,
  visible_cursor: null,
  visible_ends: turns.map((value) => ({ kind: 'end_of_turn', turn_id: value.id })),
  messages_complete: true,
  turn_ids: turns.map((value) => value.id),
  before: null,
  after: null,
});
const snapshot = (
  turns: TurnView[] = [],
  items: ItemOverview[] = [],
  history: TurnHistoryRange | null = null,
): Snapshot => ({
  scope: { kind: 'session', session_id: 's' },
  projects: [],
  sessions: [session()],
  branches: [],
  turns,
  items,
  history,
  queue_next: null,
  queue_range_id: null,
});
const historyPage = (
  id: string,
  turns: TurnView[],
  items: ItemOverview[] = [],
  branch = 'b',
): Extract<ReadPage, { kind: 'history' }> => ({
  kind: 'history',
  page: { range: range(id, turns, branch), turns, items },
});
const itemsPage = (id: string, values: ItemOverview[], turnId = 't', start = 0): ReadPage => ({
  kind: 'items',
  page: {
    range: {
      range_id: id,
      session_id: 's',
      turn_id: turnId,
      start,
      end: start + values.length,
      before: null,
      after: null,
    },
    items: values,
  },
});
const detailPage = (id: string, value: ItemDetail): ReadPage => ({
  kind: 'item_detail',
  range_id: id,
  detail: value,
});
const append = (state: Projection, offset: number, text: string, id = 'i') =>
  state.apply({
    kind: 'item_detail_update',
    session_id: 's',
    turn_id: 't',
    item_id: id,
    operation: { kind: 'text_append', content_index: 0, utf16_offset: offset, text },
  });

describe('session membership', () => {
  const archived = { ...session('bot'), archived: true };
  const projectSnapshot = (sessions: Session[]): Snapshot => ({
    ...snapshot(),
    scope: { kind: 'project', project_id: 'project' },
    sessions,
  });
  it('distinguishes unobserved sessions from explicit deletion, even before any snapshot', () => {
    const state = new Projection();
    expect(state.sessionPresence('bot')).toBe('unknown');
    state.apply({ kind: 'session_deleted', session_id: 'bot' });
    expect(state.sessionPresence('bot')).toBe('deleted');
    state.resetInstance();
    expect(state.sessionPresence('bot')).toBe('unknown');
  });
  it('applies a batch archive without replacing unrelated or newer session facts', () => {
    const state = new Projection();
    const running = { ...session('running'), active_turn_id: 'active' };
    const newer = { ...session('newer'), revision: '3' };
    const untouched = session('untouched');
    state.install(projectSnapshot([running, session('other'), newer, untouched]));
    state.apply({
      kind: 'sessions_archived',
      sessions: ['running', 'other', 'newer', 'unknown'].map((session_id) => ({ session_id, revision: '2' })),
    });
    expect(state.sessions.get('running')).toEqual({ ...running, archived: true, revision: '2' });
    expect(state.sessions.get('other')?.archived).toBe(true);
    expect(state.sessions.get('newer')).toBe(newer);
    expect(state.sessions.get('untouched')).toBe(untouched);
    expect(state.sessions.has('unknown')).toBe(false);
  });
  it('uses complete project snapshots for offline deletion without hiding archived members', () => {
    const state = new Projection();
    state.install(projectSnapshot([archived]));
    expect(state.sessionPresence('bot')).toBe('present');
    state.install(projectSnapshot([]));
    expect(state.sessionPresence('bot')).toBe('deleted');
    expect(state.sessionPresence('never-seen')).toBe('unknown');
    expect(state.sessionPresence('other')).toBe('unknown');
    state.apply({ kind: 'session', view: archived });
    expect(state.sessionPresence('bot')).toBe('present');
    state.resetInstance();
    expect(state.sessionPresence('never-seen')).toBe('unknown');
  });
});

describe('canonical turn and item projection', () => {
  it('tracks output eligibility and accepts a temporary-output rollback', () => {
    const state = new Projection();
    state.turns.set('t', turn('t'));
    const update = (has_output: boolean | null) =>
      state.apply({
        kind: 'turn_update',
        update: { session_id: 's', turn_id: 't', state: null, has_output },
      });
    update(true);
    expect(state.turns.get('t')?.has_output).toBe(true);
    update(null);
    expect(state.turns.get('t')?.has_output).toBe(true);
    update(false);
    expect(state.turns.get('t')?.has_output).toBe(false);
  });
  it('updates confirmed Turn stats independently and preserves them when omitted', () => {
    const state = new Projection();
    const baseline: TurnStats = { tool_calls: 1, edited_files: 0, coverage: 'complete' };
    state.install(snapshot([{ ...turn('t'), stats: baseline }]));
    expect(state.turns.get('t')?.stats).toBe(baseline);

    const stats: TurnStats = { tool_calls: 2, edited_files: null, coverage: 'loaded' };
    state.apply({
      kind: 'turn_update',
      update: { session_id: 's', turn_id: 't', state: null, has_output: null, stats },
    });
    expect(state.turns.get('t')?.stats).toBe(stats);
    expect(state.turns.get('t')?.has_output).toBe(false);

    state.apply({
      kind: 'turn_update',
      update: { session_id: 's', turn_id: 't', state: null, has_output: true },
    });
    expect(state.turns.get('t')).toMatchObject({ has_output: true, stats });
  });
  it('does not reuse confirmed identities or leases from another service instance', () => {
    const state = new Projection();
    const t = turn('t');
    state.install({
      ...snapshot([t], [item('i')], range('h', [t])),
      queue_next: 'old',
      queue_range_id: 'q',
    });
    state.page('s', detailPage('d', detail()));
    state.resetInstance();
    expect(state.turns.size).toBe(0);
    expect(state.items.size).toBe(0);
    expect(state.details.size).toBe(0);
    expect(state.ranges.size).toBe(0);
    expect(state.queueRanges.size).toBe(0);
    expect(state.detailRanges.size).toBe(0);
    expect(state.queueNext('s')).toBeNull();
  });
  it('releases evicted ranges and publishes the gap while protecting a reader', () => {
    const state = new Projection();
    const released = vi.fn(),
      changed = vi.fn();
    state.releaseRange = released;
    state.trimmed = changed;
    state.install(snapshot([turn('t')]));
    for (let i = 0; i < 97; i++) state.page('s', itemsPage(`r${i}`, [item(`i${i}`, 't', i)], 't', i), 'b');
    const reader = state.reader();
    reader.use('s', ['i0']);
    state.trim();
    expect(state.items.has('i0')).toBe(true);
    expect(state.items.has('i1')).toBe(false);
    expect(released).toHaveBeenCalledWith('s', 'r1');
    expect(released).not.toHaveBeenCalledWith('s', 'r0');
    expect(changed).toHaveBeenCalledWith(new Set(['s']));
    reader.release();
  });
  it('retains item identity across owner changes', () => {
    const state = new Projection(),
      value = item('i');
    state.install(snapshot([turn('t')], [value]));
    state.apply({ kind: 'turn_baseline', range_id: 'new', turn: turn('t', null, 'new') });
    expect(state.items.get('i')).toBe(value);
    expect(state.turns.get('t')?.branch_id).toBe('new');
  });
  it('replaces item detail completely to remove a temporary tail', () => {
    const state = new Projection();
    state.page('s', detailPage('d', detail('i', 't', 'temporary tail')));
    const replacement = detail('i', 't', 'confirmed');
    state.apply({
      kind: 'item_detail_update',
      session_id: 's',
      turn_id: 't',
      item_id: 'i',
      operation: { kind: 'replace', detail: replacement },
    });
    expect(state.details.get('i')).toEqual(replacement);
  });
  it('does not expose a promoted turn from its old queue lease', () => {
    const state = new Projection(),
      p = pending('p');
    state.install({ ...snapshot([p], [submitted('p', '1')]), queue_range_id: 'q' });
    expect(state.queued('s').map((value) => value.id)).toEqual(['p']);
    const finished = turn('p');
    state.apply({
      kind: 'turn_update',
      update: { session_id: 's', turn_id: 'p', state: finished.state, has_output: null },
    });
    expect(state.queued('s')).toEqual([]);
    state.page('s', historyPage('h', [finished]));
    expect(state.history('s').map((value) => value.id)).toEqual(['p']);
  });
  it.each(['running', 'finished', 'withdrawn'] as const)(
    'does not revive a %s turn from an older queue page',
    (status) => {
      const state = new Projection(),
        queued = pending('p');
      state.install({ ...snapshot([queued], [submitted('p', '1')]), queue_range_id: 'initial' });
      const next: TurnView['state'] =
        status === 'withdrawn'
          ? { kind: 'withdrawn', first_item: 'i-p', at: '' }
          : status === 'running'
            ? {
                kind: 'running',
                execution: 'conversation',
                parent: null,
                started_at: '',
                usage,
                consumed_through: null,
              }
            : turn('p').state;
      state.apply({
        kind: 'turn_update',
        update: { session_id: 's', turn_id: 'p', state: next, has_output: null },
      });
      state.page('s', {
        kind: 'queue',
        range_id: 'stale',
        page: {
          branch_id: 'b',
          after: null,
          next: null,
          turns: [queued],
          items: [submitted('p', '1')],
        },
      });
      expect(state.queued('s')).toEqual([]);
      expect(state.turns.get('p')?.state).toEqual(next);
    },
  );
  it('purges deleted sessions while retaining items belonging to other sessions', () => {
    const state = new Projection(),
      other = turn('other', null, 'b', 'other'),
      kept = item('kept', 'other');
    state.install(snapshot([turn('t'), other], [item('deleted'), kept]));
    state.apply({ kind: 'session_deleted', session_id: 's' });
    expect([...state.items.values()]).toEqual([kept]);
    expect([...state.turns.values()]).toEqual([other]);
  });
  it('orders history by parent and pending turns by full precision queue order', () => {
    const state = new Projection(),
      a = turn('a'),
      b = turn('b', 'a'),
      p = pending('p'),
      q = pending('q');
    state.install({
      ...snapshot(
        [a, b, p, q],
        [submitted('p', '9007199254740993'), submitted('q', '9007199254740992')],
        range('h', [a, b]),
      ),
      queue_range_id: 'q',
    });
    expect(state.history('s').map((value) => value.id)).toEqual(['a', 'b']);
    expect(state.queued('s').map((value) => value.id)).toEqual(['q', 'p']);
  });
  it('keeps shared history when changing branch cursors', () => {
    const state = new Projection(),
      prefix = turn('prefix'),
      old = turn('old', 'prefix'),
      next = turn('new', 'prefix', 'new');
    state.install(snapshot([prefix, old], [], range('old', [prefix, old])));
    state.install({
      ...snapshot([prefix, next], [], range('new', [prefix, next], 'new')),
      sessions: [session('s', 'new')],
    });
    expect(state.history('s').map((value) => value.id)).toEqual(['prefix', 'new']);
    expect(state.turns.has('old')).toBe(true);
  });
  it('replaces the queue proof after reconnect without exposing stale pending turns', () => {
    const state = new Projection(),
      old = pending('old'),
      retained = pending('retained');
    state.install({
      ...snapshot([old, retained], [submitted('old', '1'), submitted('retained', '2')]),
      queue_range_id: 'old-q',
    });
    state.install({ ...snapshot([retained], [submitted('retained', '2')]), queue_range_id: 'new-q' });
    expect(state.queued('s').map((value) => value.id)).toEqual(['retained']);
    expect(state.queueRanges.has('old-q')).toBe(false);
  });
  it('releases superseded queue pages without losing the loaded tail or its cursor', () => {
    const state = new Projection();
    const released = vi.fn();
    state.releaseRange = released;
    const head = pending('head');
    const tail = pending('tail');
    state.install({
      ...snapshot([head], [submitted('head', '1')]),
      queue_range_id: 'initial',
      queue_next: '1',
    });
    state.page('s', {
      kind: 'queue',
      range_id: 'tail',
      page: { branch_id: 'b', after: '1', next: '2', turns: [tail], items: [submitted('tail', '2')] },
    });
    for (let i = 0; i < 140; i++)
      state.page('s', {
        kind: 'queue',
        range_id: `head-${i}`,
        page: { branch_id: 'b', after: null, next: '1', turns: [head], items: [submitted('head', '1')] },
      });
    expect([...state.queueRanges.keys()]).toEqual(['tail', 'head-139']);
    expect(released).toHaveBeenCalledTimes(140);
    expect(released).toHaveBeenNthCalledWith(1, 's', 'initial');
    expect(state.queued('s').map((turn) => turn.id)).toEqual(['head', 'tail']);
    expect(state.queueNext('s')).toBe('2');
    state.page('s', {
      kind: 'queue',
      range_id: 'empty',
      page: { branch_id: 'b', after: null, next: null, turns: [], items: [] },
    });
    expect([...state.queueRanges.keys()]).toEqual(['empty']);
    expect(released).toHaveBeenCalledWith('s', 'tail');
    expect(state.queued('s')).toEqual([]);
    expect(state.queueNext('s')).toBeNull();
  });
  it('reopens the exhausted queue tail when more pending inputs arrive', () => {
    const state = new Projection();
    const head = pending('head');
    const tail = pending('tail');
    state.install({
      ...snapshot([head], [submitted('head', '1')]),
      sessions: [{ ...session(), queued: 2 }],
      queue_range_id: 'head',
      queue_next: '1',
    });
    state.page('s', {
      kind: 'queue',
      range_id: 'tail',
      page: { branch_id: 'b', after: '1', next: null, turns: [tail], items: [submitted('tail', '2')] },
    });
    expect(state.queueNext('s')).toBeNull();
    state.apply({ kind: 'session', view: { ...session(), queued: 3 } });
    expect(state.queueNext('s')).toBe('1');
    const added = pending('added');
    state.page('s', {
      kind: 'queue',
      range_id: 'refreshed-tail',
      page: {
        branch_id: 'b',
        after: '1',
        next: null,
        turns: [tail, added],
        items: [submitted('tail', '2'), submitted('added', '3')],
      },
    });
    expect([...state.queueRanges.keys()]).toEqual(['head', 'refreshed-tail']);
    expect(state.queued('s').map((turn) => turn.id)).toEqual(['head', 'tail', 'added']);
    expect(state.queueNext('s')).toBeNull();
  });
  it('cleans an empty selected queue when changing branches', () => {
    const state = new Projection(),
      old = pending('old');
    state.install({ ...snapshot([old], [submitted('old', '1')]), queue_range_id: 'old-q' });
    state.install({ ...snapshot(), sessions: [session('s', 'new')] });
    expect(state.queued('s')).toEqual([]);
    expect(state.queueRanges.has('old-q')).toBe(false);
    expect(state.turns.has('old')).toBe(true);
  });
  it('updates one item without serializing unrelated history', () => {
    const state = new Projection(),
      values = Array.from({ length: 600 }, (_, i) => item(String(i), 't', i));
    state.install(snapshot([turn('t')], values));
    Object.defineProperty(values[599], 'toJSON', {
      value: () => {
        throw new Error('history reserialized');
      },
    });
    for (let i = 0; i < 50; i++)
      state.apply({
        kind: 'item_update',
        update: { session_id: 's', turn_id: 't', item: item('stream', 't', i) },
      });
    expect(state.items.get('stream')?.position).toBe(49);
    expect(state.items.size).toBe(601);
  });
});

describe('reconnect history', () => {
  function beginReconnect(state: Projection, id = 's') {
    const old = turn(`${id}-old`, null, 'b', id);
    const latest = turn(`${id}-latest`, `${id}-gap`, 'b', id);
    const install = (value: TurnView, before: string | null) =>
      state.install({
        ...snapshot([value], [], { ...range(value.id, [value]), before }),
        scope: { kind: 'session', session_id: id },
        sessions: [session(id)],
      });
    install(old, null);
    state.pauseObservation(id);
    install(latest, latest.id);
  }

  it('shows only newly verified history and reports when reading the bridge fails', async () => {
    const facts = new Projection();
    beginReconnect(facts);
    const error = new Error('Bridge could not be read');
    const history = vi.fn().mockRejectedValue(error);
    const report = vi.fn();
    const publish = vi.fn();
    await restoreHistory({
      facts,
      subscriptions: { identity: () => '1/2', history },
      active: () => true,
      report,
      publish,
    });
    expect(history).toHaveBeenCalledExactlyOnceWith('s', 'b', { kind: 'before', turn_id: 's-latest' }, 20);
    expect(report).toHaveBeenCalledExactlyOnceWith(error);
    expect(publish).toHaveBeenCalledExactlyOnceWith('s');
    expect(facts.history('s').map((turn) => turn.id)).toEqual(['s-latest']);
    expect(facts.historyRecovering('s')).toBe(false);
  });

  it('stops after twelve pages when none reaches the old window', async () => {
    const facts = new Projection();
    beginReconnect(facts);
    const history = vi.fn(async () => {
      const id = `gap-${history.mock.calls.length}`;
      const response = historyPage(id, [turn(id)]);
      response.page.range.before = id;
      return response;
    });
    const report = vi.fn();
    await restoreHistory({
      facts,
      subscriptions: { identity: () => '1/2', history },
      active: () => true,
      report,
      publish: vi.fn(),
    });
    expect(history).toHaveBeenCalledTimes(12);
    expect(history).toHaveBeenLastCalledWith('s', 'b', { kind: 'before', turn_id: 'gap-11' }, 20);
    expect(report).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ message: expect.stringContaining('无法接续') }),
    );
    expect(facts.history('s').map((turn) => turn.id)).toEqual(['s-latest']);
  });

  it('does not report or finalize a failed bridge after the branch changes', async () => {
    const facts = new Projection();
    beginReconnect(facts);
    let reject!: (error: Error) => void;
    const delayed = new Promise<Extract<ReadPage, { kind: 'history' }>>((_, fail) => (reject = fail));
    const history = vi.fn(() => delayed);
    const report = vi.fn();
    const publish = vi.fn();
    const restore = restoreHistory({
      facts,
      subscriptions: { identity: () => '1/2', history },
      active: () => true,
      report,
      publish,
    });
    expect(history).toHaveBeenCalledTimes(1);
    facts.apply({ kind: 'session', view: session('s', 'other') });
    reject(new Error('Late error from the previous branch'));
    await restore;
    expect(report).not.toHaveBeenCalled();
    expect(publish).not.toHaveBeenCalled();
    expect(facts.history('s')).toEqual([]);
  });

  it('does not start the next session on a newer observation after another disconnect', async () => {
    const facts = new Projection();
    beginReconnect(facts, 'one');
    beginReconnect(facts, 'two');
    let generation = 1;
    let reject!: (error: Error) => void;
    const delayed = new Promise<Extract<ReadPage, { kind: 'history' }>>((_, fail) => (reject = fail));
    const history = vi
      .fn()
      .mockReturnValueOnce(delayed)
      .mockRejectedValue(new Error('Unexpected extra read'));
    const report = vi.fn();
    const publish = vi.fn();
    const restore = restoreHistory({
      facts,
      subscriptions: { identity: (id) => `${generation}/${id}`, history },
      active: () => true,
      report,
      publish,
    });
    expect(history).toHaveBeenCalledExactlyOnceWith(
      'one',
      'b',
      { kind: 'before', turn_id: 'one-latest' },
      20,
    );
    generation++;
    reject(new Error('Observation changed'));
    await restore;
    expect(history).toHaveBeenCalledTimes(1);
    expect(report).not.toHaveBeenCalled();
    expect(publish).not.toHaveBeenCalled();
    expect(facts.offlineHistories()).toEqual(new Set(['one', 'two']));
  });

  it('displays the old completed history until the new contiguous range is ready', () => {
    const state = new Projection();
    const oldest = turn('a'),
      middle = turn('b', 'a'),
      latest = turn('c', 'b');
    state.install(
      snapshot([oldest], [item('old', 'a')], { ...range('old', [oldest]), copy_items: { a: 'old' } }),
    );
    state.pauseObservation('s');
    state.install(snapshot([latest], [], { ...range('new', [latest]), before: 'c' }));
    expect(state.history('s').map((view) => view.id)).toEqual(['a']);
    expect(state.visibleItemsFor('s', 'b', 'a').map((value) => value.id)).toEqual(['old']);
    expect(state.before('s')).toBeNull();
    expect(state.copyItemFor('s', 'a')).toBeUndefined();
    expect(state.historyRecovery('s')).toEqual({ oldest: 'a', branchId: 'b', before: 'c', covered: false });
    state.page('s', historyPage('bridge', [oldest, middle], [item('old', 'a')]));
    expect(state.historyRecovery('s')?.covered).toBe(true);
    state.finishHistoryRecovery('s');
    expect(state.history('s').map((view) => view.id)).toEqual(['a', 'b', 'c']);
    expect(state.ranges.has('old')).toBe(false);
  });

  it.each([true, false])('retains proven process pages only with a fresh full endpoint (%s)', (full) => {
    const state = new Projection(),
      released = vi.fn(),
      t = turn('t');
    state.releaseRange = released;
    state.install(snapshot([t], [], range('old-history', [t])));
    const member = item('member', 't', 1);
    const cursor = { turn_id: 't', item_id: member.id, position: member.position };
    state.page(
      's',
      {
        kind: 'timeline',
        page: {
          range: {
            range_id: 'old-dir',
            session_id: 's',
            turn_id: 't',
            start: 1,
            end: 2,
            before: null,
            after: null,
          },
          rows: [
            {
              kind: 'group',
              start: cursor,
              end: cursor,
              item_count: 1,
              active: false,
              failed: false,
              stats: { coverage: 'complete', tool_calls: 0, edited_files: 0 },
            },
          ],
        },
      },
      'b',
    );
    state.page('s', itemsPage('old-members', [member], 't', 1), 'b');
    state.pauseObservation('s');
    expect(state.visibleItemsFor('s', 'b', 't')).toEqual([member]);
    expect(state.itemRanges.get('old-members')?.cached).toBe(true);
    expect(state.timelinePages('s', 't')[0]?.cached).toBe(true);
    state.install(
      snapshot([t], [], {
        ...range('new-history', [t]),
        visible_ends: full
          ? [{ kind: 'end_of_turn', turn_id: 't' }]
          : [{ kind: 'through_item', turn_id: 't', item_id: 'earlier' }],
      }),
    );
    state.finishHistoryRecovery('s');
    expect(state.visibleItemsFor('s', 'b', 't')).toEqual(full ? [member] : []);
    expect(released).not.toHaveBeenCalled();
  });

  it('starts the new observation without old temporary facts, even for an active turn', () => {
    const state = new Projection();
    const active = turn('t');
    active.state = {
      kind: 'running',
      execution: 'conversation',
      parent: null,
      started_at: '',
      usage,
      consumed_through: null,
    };
    const temp = { ...item('stream'), durability: 'temporary' as const };
    state.install(snapshot([active], [temp], range('old', [active])));
    state.pauseObservation('s');
    expect(state.items.has('stream')).toBe(false);
    expect(state.history('s')).toEqual([]);
    state.install(snapshot([active], [{ ...temp, durability: 'confirmed' }], range('new', [active])));
    expect(state.items.get('stream')?.durability).toBe('confirmed');
  });

  it('discards paused history across branch and instance replacement or final release', () => {
    const t = turn('t');
    for (const finish of [
      (state: Projection) => state.apply({ kind: 'session', view: session('s', 'other') }),
      (state: Projection) => state.resetInstance(),
      (state: Projection) => state.releaseObservation('s'),
    ]) {
      const state = new Projection();
      state.install(snapshot([t], [item('old')], range('old', [t])));
      state.pauseObservation('s');
      finish(state);
      expect(state.history('s')).toEqual([]);
      expect(state.ranges.has('old')).toBe(false);
    }
  });
});

describe('history ordering across observations', () => {
  const path = (length: number): TurnView[] =>
    Array.from({ length }, (_, i) =>
      turn(`m${String(i).padStart(2, '0')}`, i ? `m${String(i - 1).padStart(2, '0')}` : null),
    );
  it.each([21, 22])('does not expose cached ancestors without a history proof (%i total)', (length) => {
    const state = new Projection(),
      turns = path(length),
      recent = turns.slice(-20);
    state.install(snapshot(turns, [], range('all', turns)));
    expect(state.history('s').map((value) => value.id)).toEqual(turns.map((value) => value.id));
    state.releaseObservation('s');
    state.install(snapshot(recent, [], range('recent', recent)));
    expect(state.history('s').map((value) => value.id)).toEqual(recent.map((value) => value.id));
    expect(state.turns.has(turns[0].id)).toBe(true);
  });
  it('joins separate history pages through their immutable parent links', () => {
    const state = new Projection(),
      turns = path(12);
    state.install(snapshot());
    state.page('s', historyPage('old', turns.slice(0, 2)));
    state.page('s', historyPage('new', turns.slice(8, 10)));
    state.page('s', historyPage('live', turns.slice(6, 8)));
    state.page('s', historyPage('tail', turns.slice(10)));
    expect(state.history('s').map((value) => value.id)).toEqual(
      [...turns.slice(0, 2), ...turns.slice(6)].map((value) => value.id),
    );
    const retained = state.turns.get('m08');
    state.page('s', historyPage('middle', turns.slice(2, 6)));
    expect(state.history('s').map((value) => value.id)).toEqual(turns.map((value) => value.id));
    expect(state.turns.get('m08')).toBe(retained);
  });
  it('keeps an unanchored live tail without filling a missing link', () => {
    const state = new Projection(),
      turns = path(12);
    state.install(snapshot());
    state.page('s', historyPage('old', turns.slice(0, 2)));
    state.page('s', historyPage('tail', turns.slice(8)));
    expect(state.history('s').map((value) => value.id)).toEqual(
      [...turns.slice(0, 2), ...turns.slice(8)].map((value) => value.id),
    );
    state.page('s', historyPage('overlap', turns.slice(9)));
    expect(state.history('s')).toHaveLength(6);
    state.page('s', historyPage('middle', turns.slice(2, 8)));
    expect(state.history('s').map((value) => value.id)).toEqual(turns.map((value) => value.id));
  });
  it('ignores previous branch proofs but retains shared ancestors on a new branch', () => {
    const state = new Projection(),
      turns = path(6),
      fork = turn('fork', 'm01', 'fork');
    state.install(snapshot(turns, [], range('old', turns)));
    state.apply({ kind: 'session', view: session('s', 'fork') });
    state.page('s', historyPage('fork', [...turns.slice(0, 2), fork], [], 'fork'));
    expect(state.history('s').map((value) => value.id)).toEqual(['m00', 'm01', 'fork']);
    expect(state.turns.has('m05')).toBe(true);
  });
});

describe('bounded item facts and readers', () => {
  it('merges overlapping item pages by identity and position', () => {
    const state = new Projection(),
      first = item('first', 't', 0),
      second = item('second', 't', 1);
    state.install(snapshot([turn('t')]));
    state.page('s', itemsPage('one', [first, second]), 'b');
    state.page('s', itemsPage('two', [structuredClone(second)], 't', 1), 'b');
    expect(state.itemsFor('t').map((value) => value.id)).toEqual(['first', 'second']);
    expect(state.itemRanges.get('one')?.ids).toEqual(new Set(['first', 'second']));
    expect(state.itemRanges.get('two')?.ids).toEqual(new Set(['second']));
  });
  it('indexes a promoted input only under its new Turn', () => {
    const state = new Projection();
    const input = submitted('queued', '1');
    const execution = turn('execution');
    state.install(snapshot([pending('queued'), execution], [input]));
    const promoted = { ...input, turn_id: execution.id, position: 3 };
    state.apply({ kind: 'item_baseline', range_id: 'live', item: promoted });
    expect(state.itemsFor('queued')).toEqual([]);
    expect(state.itemsFor(execution.id)).toEqual([promoted]);
  });
  it('retains shared detail until the final lease is released', () => {
    const state = new Projection(),
      value = detail();
    state.page('s', detailPage('one', value));
    state.page('other', detailPage('two', value));
    state.releaseDetail('one');
    expect(state.details.get('i')).toBe(value);
    state.releaseDetail('two');
    expect(state.details.has('i')).toBe(false);
  });
  it('preserves a reader-protected item while other cold pages are trimmed', () => {
    const state = new Projection();
    state.install(snapshot([turn('t')]));
    const one = state.reader(),
      two = state.reader();
    one.use('s', ['i0']);
    two.use('s', ['i0']);
    for (let i = 0; i < 97; i++) state.page('s', itemsPage(`r${i}`, [item(`i${i}`, 't', i)], 't', i), 'b');
    one.release();
    expect(state.items.has('i0')).toBe(true);
    expect(state.items.has('i1')).toBe(false);
    two.release();
  });
  it('keeps a protected confirmed item after a reader releases', () => {
    const state = new Projection(),
      original = item('step');
    state.install(snapshot([turn('t')]));
    const one = state.reader(),
      two = state.reader();
    one.use('s', ['step']);
    two.use('s', ['step']);
    state.page('s', itemsPage('page', [original]), 'b');
    one.release();
    expect(state.items.get('step')).toBe(original);
    expect(state.itemRanges.has('page')).toBe(true);
    two.release();
  });
  it('confirms loaded item facts and revokes removed identities', () => {
    const state = new Projection(),
      temporary = { ...item('keep'), durability: 'temporary' as const };
    state.install(snapshot([turn('t')], [temporary, item('revoke', 't', 1)]));
    const confirmed = { ...temporary, durability: 'confirmed' as const };
    state.apply({ kind: 'item_update', update: { session_id: 's', turn_id: 't', item: confirmed } });
    state.apply({ kind: 'items_removed', session_id: 's', turn_id: 't', item_ids: ['revoke'] });
    expect(state.items.get('keep')?.durability).toBe('confirmed');
    expect(state.items.has('revoke')).toBe(false);
    expect(state.itemsFor('t').map((value) => value.id)).toEqual(['keep']);
  });
  it('invalidates all observation proofs on disconnect while retaining cached overviews', () => {
    const state = new Projection(),
      t = turn('t'),
      value = item('i');
    state.install({ ...snapshot([t], [value], range('h', [t])), queue_range_id: 'q' });
    state.page('s', itemsPage('p', [value]), 'b');
    state.page('s', detailPage('d', detail()));
    state.releaseObservation('s');
    expect(state.ranges.size).toBe(0);
    expect(state.itemRanges.size).toBe(0);
    expect(state.queueRanges.size).toBe(0);
    expect(state.detailRanges.size).toBe(0);
    expect(state.details.size).toBe(0);
    expect(state.items.get('i')).toBe(value);
    expect(state.visibleItemsFor('s', 'b', 't')).toEqual([]);
  });
  it('reconciles a reconnect baseline without exposing a revoked visible tail', () => {
    const state = new Projection(),
      t = turn('t'),
      old = item('old', 't', 1),
      replacement = item('new', 't', 1);
    state.install(snapshot([t], [old], range('old', [t])));
    state.releaseObservation('s');
    state.install(snapshot([t], [replacement], range('new', [t])));
    expect(state.visibleItemsFor('s', 'b', 't').map((value) => value.id)).toEqual(['new']);
    expect(state.items.has('old')).toBe(true);
  });
  it.each([20, 70])('preserves a terminal item page starting at %i after recovery', (start) => {
    const state = new Projection(),
      values = Array.from({ length: 70 }, (_, i) => item(`i${i}`, 't', i));
    state.install(snapshot([turn('t')]));
    state.page('s', itemsPage('old', values), 'b');
    state.releaseObservation('s');
    state.page('s', itemsPage('fresh', values.slice(start), 't', start), 'b');
    expect(state.itemRanges.get('fresh')?.range.start).toBe(start);
    expect(state.itemRanges.get('fresh')?.range.after).toBeNull();
    expect(state.itemRanges.get('fresh')?.ids.size).toBe(70 - start);
    expect(state.itemRanges.has('old')).toBe(false);
  });
  it.each([
    [20, 0],
    [0, 20],
  ])('keeps independent page edges from %i and %i', (oldStart, newStart) => {
    const state = new Projection(),
      values = Array.from({ length: 70 }, (_, i) => item(`i${i}`, 't', i));
    state.install(snapshot([turn('t')]));
    state.page('s', itemsPage('old', values.slice(oldStart), 't', oldStart), 'b');
    const fresh = itemsPage('fresh', values.slice(newStart), 't', newStart);
    if (fresh.kind !== 'items') throw new Error('expected items page');
    fresh.page.range.after = { turn_id: 't', item_id: 'i69', position: 69 };
    state.page('s', fresh, 'b');
    expect(state.itemRanges.get('old')?.range.after).toBeNull();
    expect(state.itemRanges.get('fresh')?.range.after).toEqual({
      turn_id: 't',
      item_id: 'i69',
      position: 69,
    });
    expect(state.itemsFor('t')).toHaveLength(70 - Math.min(oldStart, newStart));
  });
  it('evicts unused item pages while a reader protects the turn overview', () => {
    const state = new Projection();
    state.install(snapshot([turn('t')]));
    const reader = state.reader();
    reader.use('s', ['t']);
    for (let i = 0; i < 98; i++) state.page('s', itemsPage(`r${i}`, [item(`i${i}`, 't', i)], 't', i), 'b');
    state.trim();
    expect(state.itemRanges.size).toBe(96);
    expect(state.items.has('i0')).toBe(false);
    expect(state.turns.has('t')).toBe(true);
    reader.release();
  });
});

describe('detail streaming and branch proofs', () => {
  it('keeps truncated overview separate from the complete leased detail', () => {
    const state = new Projection(),
      text = 'x'.repeat(600);
    const preview: ItemOverview = {
      ...item('i'),
      body: {
        kind: 'message',
        source: { kind: 'assistant' },
        content: [{ kind: 'text', text: text.slice(0, 512), truncated: true }],
        submission: null,
        reply_to: null,
        has_detail: true,
      },
    };
    state.install(snapshot([turn('t')], [preview], range('h', [turn('t')])));
    expect(state.items.get('i')?.body).toEqual(preview.body);
    expect(state.details.has('i')).toBe(false);
    state.page('s', detailPage('detail', detail('i', 't', text)));
    expect(state.details.get('i')?.body).toMatchObject({ content: [{ text, truncated: false }] });
    expect(state.items.get('i')?.body).toEqual(preview.body);
    state.releaseDetail('detail');
    expect(state.details.has('i')).toBe(false);
    expect(state.items.get('i')).toBe(preview);
  });
  it('does not apply streaming detail without an active detail lease', () => {
    const state = new Projection(),
      invalid = vi.fn();
    state.invalid = invalid;
    state.page('s', detailPage('d', detail()));
    state.releaseDetail('d');
    append(state, 3, 'b');
    expect(state.details.has('i')).toBe(false);
    expect(invalid).not.toHaveBeenCalled();
  });
  it('keeps a live completion copy target out of an inherited branch range', () => {
    const state = new Projection();
    const full = turn('t');
    const running: TurnView = {
      ...full,
      state: {
        kind: 'running',
        execution: 'conversation',
        parent: null,
        started_at: '',
        usage,
        consumed_through: null,
      },
    };
    state.install(snapshot([running], [], { ...range('live', [running]), visible_ends: [null] }));
    state.apply({ kind: 'session', view: session('s', 'fork') });
    state.page('s', {
      kind: 'history',
      page: {
        range: {
          ...range('fork-history', [running], 'fork'),
          visible_ends: [{ kind: 'through_item', turn_id: 't', item_id: 'prefix' }],
          copy_items: { t: 'prefix' },
        },
        turns: [running],
        items: [],
      },
    });
    state.apply({
      kind: 'turn_update',
      update: { session_id: 's', turn_id: 't', state: full.state, has_output: true, copy_item_id: 'suffix' },
    });
    expect(state.copyItemFor('s', 't')).toBe('prefix');
    expect(state.ranges.get('fork-history')?.range.visible_ends[0]?.kind).toBe('through_item');
    expect(state.ranges.get('live')?.range.visible_ends).toEqual([{ kind: 'end_of_turn', turn_id: 't' }]);
    state.apply({ kind: 'session', view: session() });
    expect(state.copyItemFor('s', 't')).toBe('suffix');
    expect(state.visibleItemsFor('s', 'b', 't')).toEqual([]);
  });
  it('preserves incomplete history markers and explicit visible endpoints', () => {
    const state = new Projection(),
      t = turn('t'),
      a = item('a', 't', 0),
      b = item('b', 't', 1);
    const history: TurnHistoryRange = {
      ...range('h', [t]),
      messages_complete: false,
      visible_ends: [{ kind: 'through_item', turn_id: 't', item_id: 'a' }],
    };
    state.install(snapshot([t], [a], history));
    state.page('s', itemsPage('p', [a, b]), 'b');
    expect(state.ranges.get('h')?.range.messages_complete).toBe(false);
    expect(state.ranges.get('h')?.range.visible_ends).toEqual(history.visible_ends);
    expect(state.visibleItemsFor('s', 'b', 't').map((value) => value.id)).toEqual(['a']);
  });
  it('appends at UTF-16 offsets and requests recovery without modifying a gap', () => {
    const state = new Projection(),
      invalid = vi.fn();
    state.invalid = invalid;
    state.page('s', detailPage('d', detail()));
    append(state, 3, 'b');
    expect(state.details.get('i')?.body).toMatchObject({ content: [{ text: 'a😀b' }] });
    append(state, 2, 'bad');
    expect(invalid).toHaveBeenCalledWith('s', 's', 'i');
    expect(state.details.get('i')?.body).toMatchObject({ content: [{ text: 'a😀b' }] });
  });
  it('does not expose cached suffix items beyond a branch endpoint', () => {
    const state = new Projection(),
      t = turn('t'),
      values = ['a', 'b', 'c'].map((id, i) => item(id, 't', i));
    const history = {
      ...range('h', [t]),
      visible_ends: [{ kind: 'through_item' as const, turn_id: 't', item_id: 'b' }],
    };
    state.install(snapshot([t], values.slice(0, 2), history));
    state.page('s', itemsPage('p', values), 'b');
    expect(state.visibleItemsFor('s', 'b', 't').map((value) => value.id)).toEqual(['a', 'b']);
    expect(state.visibleItemsFor('s', 'other', 't')).toEqual([]);
  });
});
