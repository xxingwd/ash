import type { ScopeFacts } from './state';
import { describe, it, expect, vi } from 'vite-plus/test';
import { SessionDirectory } from './state';
import type {
  ItemDetail,
  ItemOverview,
  Session,
  HistoryWindow,
  HistoryPage,
  TurnStats,
  TurnView,
} from './protocol';
type TestPage =
  | { kind: 'timeline'; page: import('./protocol').TimelinePage }
  | { kind: 'items'; page: import('./protocol').ItemPage };
function installPage(facts: SessionDirectory, session: string, page: TestPage, branch = 'b') {
  if (page.kind === 'timeline')
    facts.content(session).installTimeline(branch, page.page, facts.content(session).processStamp());
  else facts.content(session).installGroup(branch, page.page, facts.content(session).processStamp());
}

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
  child_count: 0,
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
const range = (turns: TurnView[], branch = 'b'): HistoryWindow => ({
  branch_id: branch,
  visible_cursor: null,
  visible_ends: turns.map((value) => ({ kind: 'end_of_turn', turn_id: value.id })),
  messages_complete: true,
  turn_ids: turns.map((value) => value.id),
  before: null,
  after: null,
});
const historyPage = (turns: TurnView[], items: ItemOverview[] = [], branch = 'b'): HistoryPage => ({
  range: range(turns, branch),
  turns,
  items,
});
function observe(state: SessionDirectory, value = session()) {
  state.installMetadata({
    scope: { kind: 'session', session_id: value.id },
    projects: [],
    sessions: [value],
    branches: [],
  });
  const content = state.content(value.id);
  content.observe();
  return content;
}
const itemsPage = (values: ItemOverview[], turnId = 't', start = 0): TestPage => ({
  kind: 'items',
  page: {
    range: {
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
function installLatestQueue(
  state: SessionDirectory,
  turns: TurnView[],
  items: ItemOverview[],
  next: string | null = null,
) {
  state.content('s').installQueuePages([{ branch_id: 'b', after: null, next, turns, items }]);
}

describe('session membership', () => {
  const archived = { ...session('bot'), archived: true };
  const projectScopeFacts = (sessions: Session[]): ScopeFacts => ({
    scope: { kind: 'project', project_id: 'project' },
    projects: [],
    sessions,
    branches: [],
  });
  it('distinguishes unobserved sessions from explicit deletion, even before any metadata', () => {
    const state = new SessionDirectory();
    expect(state.sessionPresence('bot')).toBe('unknown');
    state.apply({ kind: 'session_deleted', session_id: 'bot' });
    expect(state.sessionPresence('bot')).toBe('deleted');
    state.resetInstance();
    expect(state.sessionPresence('bot')).toBe('unknown');
  });
  it('accepts fresh archive metadata without replacing newer session facts', () => {
    const state = new SessionDirectory();
    const running = { ...session('running'), active_turn_id: 'active' };
    const newer = { ...session('newer'), revision: '3' };
    const untouched = session('untouched');
    state.installMetadata(projectScopeFacts([running, session('other'), newer, untouched]));
    for (const id of ['running', 'other', 'newer']) {
      const current = state.sessions.get(id)!;
      state.putSession({ ...current, archived: true, revision: '2' });
    }
    expect(state.sessions.get('running')).toEqual({ ...running, archived: true, revision: '2' });
    expect(state.sessions.get('other')?.archived).toBe(true);
    expect(state.sessions.get('newer')).toBe(newer);
    expect(state.sessions.get('untouched')).toBe(untouched);
    expect(state.sessions.has('unknown')).toBe(false);
  });
  it('does not replace newer branch facts with an old session snapshot', () => {
    const state = new SessionDirectory();
    const newer = { ...session(), revision: '2', selected_branch_id: 'new' };
    const oldBranch = { id: 'old', session_id: 's' } as import('./protocol').Branch;
    const newBranch = { id: 'new', session_id: 's' } as import('./protocol').Branch;
    state.installMetadata({
      scope: { kind: 'session', session_id: 's' },
      projects: [],
      sessions: [newer],
      branches: [newBranch],
    });
    state.installMetadata({
      scope: { kind: 'session', session_id: 's' },
      projects: [],
      sessions: [session()],
      branches: [oldBranch],
    });
    expect(state.sessions.get('s')).toBe(newer);
    expect([...state.content('s').branches.keys()]).toEqual(['new']);
  });
  it('does not treat an omitted project member as a deletion', () => {
    const state = new SessionDirectory();
    state.installMetadata(projectScopeFacts([archived]));
    expect(state.sessionPresence('bot')).toBe('present');
    state.installMetadata(projectScopeFacts([]));
    expect(state.sessionPresence('bot')).toBe('present');
    expect(state.sessionPresence('never-seen')).toBe('unknown');
    expect(state.sessionPresence('other')).toBe('unknown');
    state.apply({ kind: 'session_deleted', session_id: 'bot' });
    state.putSession(archived);
    expect(state.sessionPresence('bot')).toBe('deleted');
    state.resetInstance();
    expect(state.sessionPresence('never-seen')).toBe('unknown');
  });
});

describe('canonical turn and item projection', () => {
  it('tracks output eligibility and accepts a temporary-output rollback', () => {
    const state = new SessionDirectory();
    const t = turn('t');
    observe(state).installHistory(historyPage([t]), true);
    const update = (has_output: boolean) =>
      state.content('s').installHistoryTurn(historyPage([{ ...t, has_output }]));
    update(true);
    expect(state.content('s').turns.get('t')?.has_output).toBe(true);
    update(false);
    expect(state.content('s').turns.get('t')?.has_output).toBe(false);
  });
  it('reads confirmed Turn stats and output together without replacing existing Items', () => {
    const state = new SessionDirectory();
    const baseline: TurnStats = { tool_calls: 1, edited_files: 0, coverage: 'complete' };
    const t = { ...turn('t'), stats: baseline };
    const i = item('i');
    observe(state).installHistory(historyPage([t], [i]), true);
    expect(state.content('s').turns.get('t')?.stats).toBe(baseline);

    const stats: TurnStats = { tool_calls: 2, edited_files: null, coverage: 'loaded' };
    state.content('s').installHistoryTurn(historyPage([{ ...t, has_output: true, stats }]));
    expect(state.content('s').turns.get('t')).toMatchObject({ has_output: true, stats });
    expect(state.content('s').items.get(i.id)).toBe(i);
  });
  it('cannot replace the completed state and visible endpoint with an older running read', () => {
    const state = new SessionDirectory();
    const t = turn('t');
    observe(state).installHistory(historyPage([t]), true);
    const running: TurnView = {
      ...t,
      state: {
        kind: 'running',
        execution: 'conversation',
        parent: null,
        started_at: '',
        usage,
        consumed_through: null,
      },
    };
    const page = historyPage([running]);
    page.range.visible_ends[0] = null;
    state.content('s').installHistoryTurn(page);
    expect(state.content('s').turns.get(t.id)).toBe(t);
    expect([...state.content('s').ranges.values()][0]?.range.visible_ends).toEqual([
      { kind: 'end_of_turn', turn_id: 't' },
    ]);
  });
  it('does not reuse confirmed identities or history windows from another service instance', () => {
    const state = new SessionDirectory();
    const t = turn('t');
    observe(state).installHistory(historyPage([t], [item('i')]), true);
    installLatestQueue(state, [pending('p')], [submitted('p', '1')], '1');
    state.resetInstance();
    expect(state.content('s').turns.size).toBe(0);
    expect(state.content('s').items.size).toBe(0);
    expect(state.content('s').ranges.size).toBe(0);
    expect(state.content('s').queuePages.size).toBe(0);
    expect(state.content('s').queueNext()).toBeNull();
  });
  it('releases evicted ranges and publishes the gap while protecting a reader', () => {
    const state = new SessionDirectory();
    const changed = vi.fn();
    state.trimmed = changed;
    observe(state).installHistory(historyPage([turn('t')]), true);
    for (let i = 0; i < 97; i++) installPage(state, 's', itemsPage([item(`i${i}`, 't', i)], 't', i), 'b');
    const reader = state.reader();
    reader.use('s', ['i0']);
    state.content('s').trim();
    expect(state.content('s').items.has('i0')).toBe(true);
    expect(state.content('s').items.has('i1')).toBe(false);
    expect(changed).toHaveBeenCalledWith('s');
    reader.release();
  });
  it('retains item identity across owner changes', () => {
    const state = new SessionDirectory(),
      value = item('i');
    observe(state).installHistory(historyPage([turn('t')], [value]), true);
    state.content('s').turns.set('t', turn('t', null, 'new'));
    expect(state.content('s').items.get('i')).toBe(value);
    expect(state.content('s').turns.get('t')?.branch_id).toBe('new');
  });
  it('does not expose a promoted turn from its old queue page', () => {
    const state = new SessionDirectory(),
      p = pending('p');
    observe(state);
    installLatestQueue(state, [p], [submitted('p', '1')]);
    expect(
      state
        .content('s')
        .queued()
        .map((value) => value.id),
    ).toEqual(['p']);
    const finished = turn('p');
    state.content('s').installHistory(historyPage([finished]));
    expect(state.content('s').queued()).toEqual([]);
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual(['p']);
  });
  it.each(['running', 'finished', 'withdrawn'] as const)(
    'does not revive a %s turn from an older queue page',
    (status) => {
      const state = new SessionDirectory(),
        queued = pending('p');
      observe(state);
      installLatestQueue(state, [queued], [submitted('p', '1')]);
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
      if (status === 'withdrawn') installLatestQueue(state, [{ ...queued, state: next }], []);
      else state.content('s').installHistory(historyPage([{ ...turn('p'), state: next }]), true);
      state.content('s').installQueuePages([
        {
          branch_id: 'b',
          after: null,
          next: null,
          turns: [queued],
          items: [submitted('p', '1')],
        },
      ]);
      expect(state.content('s').queued()).toEqual([]);
      expect(state.content('s').turns.get('p')?.state).toEqual(next);
    },
  );
  it('purges deleted sessions while retaining items belonging to other sessions', () => {
    const state = new SessionDirectory(),
      other = turn('other', null, 'b', 'other'),
      kept = item('kept', 'other');
    observe(state).installHistory(historyPage([turn('t')], [item('deleted')]), true);
    const otherContent = observe(state, session('other'));
    otherContent.installHistory(historyPage([other], [kept]));
    state.apply({ kind: 'session_deleted', session_id: 's' });
    expect([...state.content('other').items.values()]).toEqual([kept]);
    expect([...state.content('other').turns.values()]).toEqual([other]);
    expect(state.content('s').items.size).toBe(0);
  });
  it('orders history by parent and pending turns by full precision queue order', () => {
    const state = new SessionDirectory(),
      a = turn('a'),
      b = turn('b', 'a'),
      p = pending('p'),
      q = pending('q');
    observe(state).installHistory(historyPage([a, b]), true);
    installLatestQueue(
      state,
      [p, q],
      [submitted('p', '9007199254740993'), submitted('q', '9007199254740992')],
    );
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual(['a', 'b']);
    expect(
      state
        .content('s')
        .queued()
        .map((value) => value.id),
    ).toEqual(['q', 'p']);
  });
  it('keeps shared history when changing branch cursors', () => {
    const state = new SessionDirectory(),
      prefix = turn('prefix'),
      old = turn('old', 'prefix'),
      next = turn('new', 'prefix', 'new');
    observe(state).installHistory(historyPage([prefix, old]), true);
    observe(state, session('s', 'new')).installHistory(historyPage([prefix, next], [], 'new'), true);
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual(['prefix', 'new']);
    expect(state.content('s').turns.has('old')).toBe(true);
  });
  it('replaces the queue proof after reconnect without exposing stale pending turns', () => {
    const state = new SessionDirectory(),
      old = pending('old'),
      retained = pending('retained');
    observe(state);
    installLatestQueue(state, [old, retained], [submitted('old', '1'), submitted('retained', '2')]);
    state.releaseObservation('s', true);
    observe(state);
    expect(state.content('s').queued()).toEqual([]);
    installLatestQueue(state, [retained], [submitted('retained', '2')]);
    expect(
      state
        .content('s')
        .queued()
        .map((value) => value.id),
    ).toEqual(['retained']);
    expect(state.content('s').queueCursors('b')).toEqual([null]);
  });
  it('replaces local cursor pages without releasing server ranges', () => {
    const state = new SessionDirectory();
    const head = pending('head'),
      tail = pending('tail');
    observe(state);
    installLatestQueue(state, [head], [submitted('head', '1')], '1');
    state
      .content('s')
      .installQueuePages([
        { branch_id: 'b', after: '1', next: null, turns: [tail], items: [submitted('tail', '2')] },
      ]);
    expect(
      state
        .content('s')
        .queued()
        .map((turn) => turn.id),
    ).toEqual(['head', 'tail']);
    state.content('s').installQueuePages([{ branch_id: 'b', after: '1', next: null, turns: [], items: [] }]);
    expect(
      state
        .content('s')
        .queued()
        .map((turn) => turn.id),
    ).toEqual(['head']);
  });
  it('cleans an empty selected queue when changing branches', () => {
    const state = new SessionDirectory(),
      old = pending('old');
    observe(state);
    installLatestQueue(state, [old], [submitted('old', '1')]);
    observe(state, session('s', 'new'));
    expect(state.content('s').queued()).toEqual([]);
    expect(state.content('s').queueCursors('b')).toEqual([]);
    expect(state.content('s').turns.has('old')).toBe(true);
  });
  it('updates one item without serializing unrelated history', () => {
    const state = new SessionDirectory(),
      values = Array.from({ length: 600 }, (_, i) => item(String(i), 't', i));
    observe(state).installHistory(historyPage([turn('t')], values), true);
    state.reader().use('s', ['t']);
    Object.defineProperty(values[599], 'toJSON', {
      value: () => {
        throw new Error('history reserialized');
      },
    });
    for (let i = 0; i < 50; i++) state.content('s').installItemOverviews([item('stream', 't', i)]);
    expect(state.content('s').items.get('stream')?.position).toBe(49);
    expect(state.content('s').items.size).toBe(601);
  });
});

describe('reconnect history', () => {
  it('displays the old completed history until the new contiguous range is ready', () => {
    const state = new SessionDirectory();
    const oldest = turn('a'),
      middle = turn('b', 'a'),
      latest = turn('c', 'b');
    observe(state).installHistory(
      { range: { ...range([oldest]), copy_items: { a: 'old' } }, turns: [oldest], items: [item('old', 'a')] },
      true,
    );
    state.releaseObservation('s', true);
    observe(state).installHistory(
      { range: { ...range([latest]), before: 'c' }, turns: [latest], items: [] },
      true,
    );
    expect(
      state
        .content('s')
        .history()
        .map((view) => view.id),
    ).toEqual(['a']);
    expect(
      state
        .content('s')
        .visibleItemsFor('b', 'a')
        .map((value) => value.id),
    ).toEqual(['old']);
    expect(state.content('s').historyEdges().before).toBeNull();
    expect(state.content('s').copyItemFor('a')).toBeUndefined();
    expect(state.content('s').historyRecovering()).toBe(true);
    state.content('s').installHistory(historyPage([oldest, middle], [item('old', 'a')]));
    state.content('s').finishHistoryRecovery();
    expect(
      state
        .content('s')
        .history()
        .map((view) => view.id),
    ).toEqual(['a', 'b', 'c']);
    expect([...state.content('s').ranges.values()].some((entry) => entry.offline)).toBe(false);
  });

  it.each([true, false])('retains proven process pages only with a fresh full endpoint (%s)', (full) => {
    const state = new SessionDirectory(),
      t = turn('t');
    observe(state).installHistory(historyPage([t]), true);
    const member = item('member', 't', 1);
    const cursor = { turn_id: 't', item_id: member.id, position: member.position };
    installPage(
      state,
      's',
      {
        kind: 'timeline',
        page: {
          range: {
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
              tool_preview: null,
              failed: false,
              stats: { coverage: 'complete', tool_calls: 0, edited_files: 0 },
            },
          ],
        },
      },
      'b',
    );
    installPage(state, 's', itemsPage([member], 't', 1), 'b');
    state.releaseObservation('s', true);
    expect(state.content('s').visibleItemsFor('b', 't')).toEqual([member]);
    expect([...state.content('s').itemRanges.values()].find((entry) => entry.range.start === 1)?.cached).toBe(
      true,
    );
    expect(state.content('s').timelinePages('t')[0]?.cached).toBe(true);
    observe(state).installHistory(
      {
        range: {
          ...range([t]),
          visible_ends: full
            ? [{ kind: 'end_of_turn', turn_id: 't' }]
            : [{ kind: 'through_item', turn_id: 't', item_id: 'earlier' }],
        },
        turns: [t],
        items: [],
      },
      true,
    );
    state.content('s').finishHistoryRecovery();
    expect(state.content('s').visibleItemsFor('b', 't')).toEqual(full ? [member] : []);
  });

  it('starts the new observation without old temporary facts, even for an active turn', () => {
    const state = new SessionDirectory();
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
    observe(state).installHistory(historyPage([active], [temp]), true);
    state.releaseObservation('s', true);
    expect(state.content('s').items.has('stream')).toBe(false);
    expect(state.content('s').history()).toEqual([]);
    observe(state).installHistory(historyPage([active], [{ ...temp, durability: 'confirmed' }]), true);
    expect(state.content('s').items.get('stream')?.durability).toBe('confirmed');
  });

  it('discards paused history across branch and instance replacement or final release', () => {
    const t = turn('t');
    for (const finish of [
      (state: SessionDirectory) => state.putSession(session('s', 'other')),
      (state: SessionDirectory) => state.resetInstance(),
      (state: SessionDirectory) => state.content('s').releaseObservation(),
    ]) {
      const state = new SessionDirectory();
      observe(state).installHistory(historyPage([t], [item('old')]), true);
      state.releaseObservation('s', true);
      finish(state);
      expect(state.content('s').history()).toEqual([]);
      expect(state.content('s').ranges.size).toBe(0);
    }
  });
});

describe('history ordering across observations', () => {
  const path = (length: number): TurnView[] =>
    Array.from({ length }, (_, i) =>
      turn(`m${String(i).padStart(2, '0')}`, i ? `m${String(i - 1).padStart(2, '0')}` : null),
    );
  it.each([21, 22])('does not expose cached ancestors without a history proof (%i total)', (length) => {
    const state = new SessionDirectory(),
      turns = path(length),
      recent = turns.slice(-20);
    observe(state).installHistory(historyPage(turns), true);
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual(turns.map((value) => value.id));
    state.content('s').releaseObservation();
    observe(state).installHistory(historyPage(recent), true);
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual(recent.map((value) => value.id));
    expect(state.content('s').turns.has(turns[0].id)).toBe(true);
  });
  it('keeps newer live turns and item references when installing older durable history', () => {
    const state = new SessionDirectory();
    const live = { ...turn('t'), has_output: true };
    const streaming = { ...item('stream', 't'), durability: 'temporary' as const };
    const confirmed = item('stable', 't', 1);
    observe(state).installHistory(historyPage([live], [streaming, confirmed]), true);
    const staleTurn = { ...live, has_output: false };
    const staleStreaming = { ...streaming, durability: 'confirmed' as const };
    const staleConfirmed = { ...confirmed, body: { kind: 'context' as const, text: 'old' } };
    state.content('s').installHistory(historyPage([staleTurn], [staleStreaming, staleConfirmed]));
    expect(state.content('s').turns.get('t')).toBe(live);
    expect(state.content('s').items.get('stream')).toBe(streaming);
    expect(state.content('s').items.get('stable')).toBe(confirmed);
    expect(state.content('s').visibleItemsFor('b', 't')).toEqual([streaming, confirmed]);
  });
  it('does not release local history when trimming old direct windows', () => {
    const state = new SessionDirectory();
    observe(state);
    for (let i = 0; i < 100; i++) state.content('s').installHistory(historyPage([turn(String(i))]));
    state.content('s').trim();
    expect(state.content('s').ranges.size).toBeLessThanOrEqual(96);
  });
  it('joins pages by parent rather than their own first and last cursors', () => {
    const content = observe(new SessionDirectory());
    const old = turn('old');
    const next = turn('new', old.id);
    for (const value of [next, old]) {
      const page = historyPage([value]);
      page.range.before = value.id;
      page.range.after = value.id;
      content.installHistory(page);
    }
    expect(content.history().map((value) => value.id)).toEqual(['old', 'new']);
  });
  it('joins separate history pages through their immutable parent links', () => {
    const state = new SessionDirectory(),
      turns = path(12);
    observe(state);
    state.content('s').installHistory(historyPage(turns.slice(0, 2)));
    state.content('s').installHistory(historyPage(turns.slice(8, 10)));
    state.content('s').installHistory(historyPage(turns.slice(6, 8)));
    state.content('s').installHistory(historyPage(turns.slice(10)));
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual([...turns.slice(0, 2), ...turns.slice(6)].map((value) => value.id));
    const retained = state.content('s').turns.get('m08');
    state.content('s').installHistory(historyPage(turns.slice(2, 6)));
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual(turns.map((value) => value.id));
    expect(state.content('s').turns.get('m08')).toBe(retained);
  });
  it('keeps an unanchored live tail without filling a missing link', () => {
    const state = new SessionDirectory(),
      turns = path(12);
    observe(state);
    state.content('s').installHistory(historyPage(turns.slice(0, 2)));
    state.content('s').installHistory(historyPage(turns.slice(8)));
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual([...turns.slice(0, 2), ...turns.slice(8)].map((value) => value.id));
    state.content('s').installHistory(historyPage(turns.slice(9)));
    expect(state.content('s').history()).toHaveLength(6);
    state.content('s').installHistory(historyPage(turns.slice(2, 8)));
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual(turns.map((value) => value.id));
  });
  it('keeps disconnected recovery windows separate until an ordinary page connects them', () => {
    const state = new SessionDirectory(),
      turns = path(6);
    observe(state).installHistory(historyPage(turns.slice(0, 2)), true);
    const content = state.content('s');
    content.pauseObservation();
    content.acceptHistoryRecovery('m01');
    content.installHistory(historyPage(turns.slice(5)), true);
    expect(content.history().map((value) => value.id)).toEqual(['m00', 'm01']);
    content.installHistory(historyPage(turns.slice(2, 5)), true);
    expect(content.history().map((value) => value.id)).toEqual(turns.map((value) => value.id));
  });
  it('finds recovery edges across reverse-ordered pages without joining a disconnected tail', () => {
    const state = new SessionDirectory();
    const turns = path(20);
    const content = observe(state);
    const tail = historyPage(turns.slice(18));
    tail.range.after = 'm19';
    content.installHistory(tail, true);
    for (let end = 16; end > 0; end -= 4) {
      const page = historyPage(turns.slice(end - 4, end));
      page.range.before = end === 4 ? 'm00' : null;
      content.installHistory(page, true);
    }
    content.acceptHistoryRecovery('m00');
    expect(content.history().map(({ id }) => id)).toEqual(turns.slice(0, 16).map(({ id }) => id));
    expect(content.historyEdges()).toEqual({ before: 'm00', after: null });
    content.installHistory(historyPage(turns.slice(16, 18)), true);
    expect(content.history().map(({ id }) => id)).toEqual(turns.map(({ id }) => id));
    expect(content.historyEdges()).toEqual({ before: 'm00', after: 'm19' });
  });
  it('keeps loaded complete ancestors across an edit, not the partial fork Turn or its suffix', () => {
    const state = new SessionDirectory();
    const turns = path(6);
    const values = turns.map(({ id }) => item(`${id}-text`, id, 0));
    const content = observe(state);
    const oldPage = historyPage(turns.slice(1), values.slice(1));
    oldPage.range.before = 'm01';
    content.installHistory(oldPage, true);
    const fork = { kind: 'through_item', turn_id: 'm04', item_id: 'm04-text' } as const;
    content.retainEditPrefix('edit', fork);
    state.putSession(session('s', 'edit'));
    expect(content.history().map(({ id }) => id)).toEqual(['m01', 'm02', 'm03']);
    expect(content.historyEdges().before).toBe('m01');
    expect(content.visibleItemsFor('edit', 'm03')).toEqual([values[3]]);
    expect(content.visibleItemsFor('edit', 'm04')).toEqual([]);
    expect(content.visibleItemsFor('edit', 'm05')).toEqual([]);
    const replacement = historyPage(turns.slice(2, 5), values.slice(2, 5), 'edit');
    replacement.range.visible_ends[2] = fork;
    replacement.range.before = 'm02';
    content.installHistory(replacement, true);
    expect(content.history().map(({ id }) => id)).toEqual(['m01', 'm02', 'm03', 'm04']);
    expect(content.historyEdges().before).toBe('m01');
  });
  it('ignores previous branch proofs but retains shared ancestors on a new branch', () => {
    const state = new SessionDirectory(),
      turns = path(6),
      fork = turn('fork', 'm01', 'fork');
    observe(state).installHistory(historyPage(turns), true);
    state.putSession(session('s', 'fork'));
    state.content('s').installHistory(historyPage([...turns.slice(0, 2), fork], [], 'fork'));
    expect(
      state
        .content('s')
        .history()
        .map((value) => value.id),
    ).toEqual(['m00', 'm01', 'fork']);
    expect(state.content('s').turns.has('m05')).toBe(true);
  });
});

describe('bounded item facts and readers', () => {
  it('filters collaborator process windows by the target branch rather than the observer branch', () => {
    const state = new SessionDirectory();
    observe(state).turns.set('t', turn('t', null, 'target', 'owner'));
    state.putSession(session('owner', 'target'));
    const cursor = { turn_id: 't', item_id: 'i', position: 0 };
    state.content('s').installTimeline(
      'target',
      {
        range: { session_id: 'owner', turn_id: 't', start: 0, end: 1, before: null, after: null },
        rows: [{ kind: 'item', item: item('i') }],
      },
      state.content('s').processStamp(),
    );
    expect(state.content('s').timelineRows('t')).toEqual([{ kind: 'item', cursor }]);
    state.putSession(session('owner', 'other'));
    expect(state.content('s').timelineRows('t')).toEqual([]);
  });
  it('isolates cross-owner process windows between observing sessions', () => {
    const state = new SessionDirectory();
    observe(state).turns.set('t', turn('t', null, 'target', 'owner'));
    state.putSession(session('other-reader', 'b'));
    state.putSession(session('owner', 'target'));
    const page = {
      range: { session_id: 'owner', turn_id: 't', start: 0, end: 1, before: null, after: null },
      rows: [{ kind: 'item' as const, item: item('i') }],
    };
    const first = state.content('s');
    const second = state.content('other-reader');
    first.installTimeline('target', page, first.processStamp());
    expect(first.timelineRows('t')).toHaveLength(1);
    expect(second.timelineRows('t')).toEqual([]);
    second.installTimeline('target', page, second.processStamp());
    first.releaseObservation();
    expect(first.timelineRows('t')).toEqual([]);
    expect(second.timelineRows('t')).toHaveLength(1);
    state.putSession(session('owner', 'other'));
    expect(second.timelineRows('t')).toEqual([]);
  });
  it('merges overlapping item pages by identity and position', () => {
    const state = new SessionDirectory(),
      first = item('first', 't', 0),
      second = item('second', 't', 1);
    observe(state).installHistory(historyPage([turn('t')]), true);
    installPage(state, 's', itemsPage([first, second]), 'b');
    installPage(state, 's', itemsPage([structuredClone(second)], 't', 1), 'b');
    expect(
      state
        .content('s')
        .itemsFor('t')
        .map((value) => value.id),
    ).toEqual(['first', 'second']);
    expect([...state.content('s').itemRanges.values()].find((entry) => entry.range.start === 0)?.ids).toEqual(
      new Set(['first', 'second']),
    );
    expect([...state.content('s').itemRanges.values()].find((entry) => entry.range.start === 1)?.ids).toEqual(
      new Set(['second']),
    );
  });
  it('indexes a promoted input only under its new Turn', () => {
    const state = new SessionDirectory();
    const input = submitted('queued', '1');
    const execution = turn('execution');
    observe(state).installHistory(historyPage([execution]), true);
    installLatestQueue(state, [pending('queued')], [input]);
    const promoted = { ...input, turn_id: execution.id, position: 3 };
    state.content('s').installItemOverviews([promoted]);
    expect(state.content('s').itemsFor('queued')).toEqual([]);
    expect(state.content('s').itemsFor(execution.id)).toEqual([promoted]);
  });
  it('preserves a reader-protected item while other cold pages are trimmed', () => {
    const state = new SessionDirectory();
    observe(state).installHistory(historyPage([turn('t')]), true);
    const one = state.reader(),
      two = state.reader();
    one.use('s', ['i0']);
    two.use('s', ['i0']);
    for (let i = 0; i < 97; i++) installPage(state, 's', itemsPage([item(`i${i}`, 't', i)], 't', i), 'b');
    one.release();
    expect(state.content('s').items.has('i0')).toBe(true);
    expect(state.content('s').items.has('i1')).toBe(false);
    two.release();
  });
  it('keeps a protected confirmed item after a reader releases', () => {
    const state = new SessionDirectory(),
      original = item('step');
    observe(state).installHistory(historyPage([turn('t')]), true);
    const one = state.reader(),
      two = state.reader();
    one.use('s', ['step']);
    two.use('s', ['step']);
    installPage(state, 's', itemsPage([original]), 'b');
    one.release();
    expect(state.content('s').items.get('step')).toBe(original);
    expect([...state.content('s').itemRanges.values()].some((entry) => entry.ids.has('step'))).toBe(true);
    two.release();
  });
  it('confirms loaded item facts and revokes removed identities', () => {
    const state = new SessionDirectory(),
      temporary = { ...item('keep'), durability: 'temporary' as const };
    observe(state).installHistory(
      historyPage([turn('t')], [temporary, { ...item('revoke', 't', 1), durability: 'temporary' }]),
      true,
    );
    const confirmed = { ...temporary, durability: 'confirmed' as const };
    state.content('s').installItemOverviews([confirmed]);
    state.apply({ kind: 'items_removed', session_id: 's', turn_id: 't', item_ids: ['revoke'] });
    expect(state.content('s').items.get('keep')?.durability).toBe('confirmed');
    expect(state.content('s').items.has('revoke')).toBe(false);
    expect(
      state
        .content('s')
        .itemsFor('t')
        .map((value) => value.id),
    ).toEqual(['keep']);
  });
  it('invalidates all observation proofs on disconnect while retaining cached overviews', () => {
    const state = new SessionDirectory(),
      t = turn('t'),
      value = item('i');
    observe(state).installHistory(historyPage([t], [value]), true);
    installPage(state, 's', itemsPage([value]), 'b');
    state.content('s').releaseObservation();
    expect(state.content('s').ranges.size).toBe(0);
    expect(state.content('s').itemRanges.size).toBe(0);
    expect(state.content('s').queuePages.size).toBe(0);
    expect(state.content('s').items.get('i')).toBe(value);
    expect(state.content('s').visibleItemsFor('b', 't')).toEqual([]);
  });
  it('reconciles a reconnect baseline without exposing a revoked visible tail', () => {
    const state = new SessionDirectory(),
      t = turn('t'),
      old = item('old', 't', 1),
      replacement = item('new', 't', 1);
    observe(state).installHistory(historyPage([t], [old]), true);
    state.content('s').releaseObservation();
    observe(state).installHistory(historyPage([t], [replacement]), true);
    expect(
      state
        .content('s')
        .visibleItemsFor('b', 't')
        .map((value) => value.id),
    ).toEqual(['new']);
    expect(state.content('s').items.has('old')).toBe(true);
  });
  it.each([20, 70])('preserves a terminal item page starting at %i after recovery', (start) => {
    const state = new SessionDirectory(),
      values = Array.from({ length: 70 }, (_, i) => item(`i${i}`, 't', i));
    observe(state).installHistory(historyPage([turn('t')]), true);
    installPage(state, 's', itemsPage(values), 'b');
    state.content('s').releaseObservation();
    expect(state.content('s').itemRanges.size).toBe(0);
    installPage(state, 's', itemsPage(values.slice(start), 't', start), 'b');
    expect(
      [...state.content('s').itemRanges.values()].find((entry) => entry.range.start === start)?.range.start,
    ).toBe(start);
    expect(
      [...state.content('s').itemRanges.values()].find((entry) => entry.range.start === start)?.range.after,
    ).toBeNull();
    expect(
      [...state.content('s').itemRanges.values()].find((entry) => entry.range.start === start)?.ids.size,
    ).toBe(70 - start);
  });
  it.each([
    [20, 0],
    [0, 20],
  ])('keeps independent page edges from %i and %i', (oldStart, newStart) => {
    const state = new SessionDirectory(),
      values = Array.from({ length: 70 }, (_, i) => item(`i${i}`, 't', i));
    observe(state).installHistory(historyPage([turn('t')]), true);
    installPage(state, 's', itemsPage(values.slice(oldStart), 't', oldStart), 'b');
    const fresh = itemsPage(values.slice(newStart), 't', newStart);
    if (fresh.kind !== 'items') throw new Error('expected items page');
    fresh.page.range.after = { turn_id: 't', item_id: 'i69', position: 69 };
    installPage(state, 's', fresh, 'b');
    expect(
      [...state.content('s').itemRanges.values()].find((entry) => entry.range.start === oldStart)?.range
        .after,
    ).toBeNull();
    expect(
      [...state.content('s').itemRanges.values()].find((entry) => entry.range.start === newStart)?.range
        .after,
    ).toEqual({
      turn_id: 't',
      item_id: 'i69',
      position: 69,
    });
    expect(state.content('s').itemsFor('t')).toHaveLength(70 - Math.min(oldStart, newStart));
  });
  it('evicts unused item pages while a reader protects the turn overview', () => {
    const state = new SessionDirectory();
    observe(state).installHistoryTurn(historyPage([turn('t')]));
    const reader = state.reader();
    reader.use('s', ['t']);
    for (let i = 0; i < 98; i++) installPage(state, 's', itemsPage([item(`i${i}`, 't', i)], 't', i), 'b');
    state.content('s').trim();
    expect(state.content('s').itemRanges.size).toBe(96);
    expect(state.content('s').items.has('i0')).toBe(false);
    expect(state.content('s').turns.has('t')).toBe(true);
    reader.release();
  });
});

describe('detail streaming and branch proofs', () => {
  it('keeps truncated overview separate from the complete cached detail', () => {
    const state = new SessionDirectory(),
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
    observe(state).installHistory(historyPage([turn('t')], [preview]), true);
    expect(state.content('s').items.get('i')?.body).toEqual(preview.body);
    const cache = state.content('s').details;
    cache.put('b', detail('i', 't', text));
    expect(cache.get('b', 'i')?.body).toMatchObject({ content: [{ text, truncated: false }] });
    expect(state.content('s').items.get('i')).toBe(preview);
  });
  it('keeps a live completion copy target out of an inherited branch range', () => {
    const state = new SessionDirectory();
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
    observe(state).installHistory(
      { range: { ...range([running]), visible_ends: [null] }, turns: [running], items: [] },
      true,
    );
    state.putSession(session('s', 'fork'));
    state.content('s').installHistory({
      range: {
        ...range([running], 'fork'),
        visible_ends: [{ kind: 'through_item', turn_id: 't', item_id: 'prefix' }],
        copy_items: { t: 'prefix' },
      },
      turns: [running],
      items: [],
    });
    const complete = historyPage([{ ...full, has_output: true }]);
    complete.range.copy_items = { t: 'suffix' };
    state.content('s').installHistoryTurn(complete);
    expect(state.content('s').copyItemFor('t')).toBe('prefix');
    expect(
      [...state.content('s').ranges.values()].find((entry) => entry.range.branch_id === 'fork')?.range
        .visible_ends[0]?.kind,
    ).toBe('through_item');
    expect(
      [...state.content('s').ranges.values()].find((entry) => entry.range.branch_id === 'b')?.range
        .visible_ends,
    ).toEqual([null]);
    state.putSession(session());
    state.content('s').installHistoryTurn(complete);
    expect(
      [...state.content('s').ranges.values()].find((entry) => entry.range.branch_id === 'b')?.range
        .visible_ends,
    ).toEqual([{ kind: 'end_of_turn', turn_id: 't' }]);
    expect(state.content('s').copyItemFor('t')).toBe('suffix');
    expect(state.content('s').visibleItemsFor('b', 't')).toEqual([]);
  });
  it('preserves incomplete history markers and explicit visible endpoints', () => {
    const state = new SessionDirectory(),
      t = turn('t'),
      a = item('a', 't', 0),
      b = item('b', 't', 1);
    const history: HistoryWindow = {
      ...range([t]),
      messages_complete: false,
      visible_ends: [{ kind: 'through_item', turn_id: 't', item_id: 'a' }],
    };
    observe(state).installHistory({ range: history, turns: [t], items: [a] }, true);
    installPage(state, 's', itemsPage([a, b]), 'b');
    expect([...state.content('s').ranges.values()][0]?.range.messages_complete).toBe(false);
    expect([...state.content('s').ranges.values()][0]?.range.visible_ends).toEqual(history.visible_ends);
    expect(
      state
        .content('s')
        .visibleItemsFor('b', 't')
        .map((value) => value.id),
    ).toEqual(['a']);
  });
  it('does not expose cached suffix items beyond a branch endpoint', () => {
    const state = new SessionDirectory(),
      t = turn('t'),
      values = ['a', 'b', 'c'].map((id, i) => item(id, 't', i));
    const history = {
      ...range([t]),
      visible_ends: [{ kind: 'through_item' as const, turn_id: 't', item_id: 'b' }],
    };
    observe(state).installHistory({ range: history, turns: [t], items: values.slice(0, 2) }, true);
    installPage(state, 's', itemsPage(values), 'b');
    expect(
      state
        .content('s')
        .visibleItemsFor('b', 't')
        .map((value) => value.id),
    ).toEqual(['a', 'b']);
    expect(state.content('s').visibleItemsFor('other', 't')).toEqual([]);
  });
});
