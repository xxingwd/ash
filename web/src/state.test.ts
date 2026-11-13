import { describe, it, expect } from 'vite-plus/test';
import { Projection } from './state';
import { processGaps } from './process-ranges';
import type { Message, Session, Snapshot } from './protocol';
const usage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
const input = (id: string, order = '1'): Message => ({
  id,
  session_id: 's',
  branch_id: 'b',
  parent_id: null,
  role: 'user',
  kind: 'normal',
  overview: {
    user_receipts: [],
    outside: [`part-${id}`],
    process_count: 0,
    tool_count: 0,
    copy: null,
    has_output: true,
    phase: 'working',
  },
  parts: [{ id: `part-${id}`, position: 0, durability: 'confirmed', body: { kind: 'text', text: 'same' } }],
  queue_order: order,
  queue: { kind: 'queued' },
  execution: null,
  reply_to: null,
  mode: 'followup',
  origin: { kind: 'user' },
  created_at: '',
});
const output = (): Message => ({
  ...input('out'),
  role: 'assistant',
  queue_order: null,
  queue: null,
  execution: { kind: 'running', started_at: '', usage },
});
const snapshot = (messages: Message[]): Snapshot => ({
  history: null,
  queue_next: null,
  queue_range_id: null,
  communications: { entries: [], before: null },
  scope: { kind: 'session', session_id: 's' },
  projects: [],
  sessions: [],
  branches: [],
  messages,
});
describe('session membership', () => {
  const session = { id: 'bot', project_id: 'project', archived: true } as Session;
  const projectSnapshot = (sessions: Session[]): Snapshot => ({
    ...snapshot([]),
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

  it('uses complete project snapshots for offline deletion without hiding archived members', () => {
    const state = new Projection();
    state.install(projectSnapshot([session]));
    expect(state.sessionPresence('bot')).toBe('present');
    state.install(projectSnapshot([]));
    expect(state.sessionPresence('bot')).toBe('deleted');
    expect(state.sessionPresence('never-seen')).toBe('unknown');
    expect(state.sessionPresence('other')).toBe('unknown');
    state.apply({ kind: 'session', view: session });
    expect(state.sessionPresence('bot')).toBe('present');
    state.resetInstance();
    expect(state.sessionPresence('never-seen')).toBe('unknown');
  });
});

describe('canonical message projection', () => {
  it('does not reuse confirmed identities from another service instance', () => {
    const state = new Projection();
    state.put(input('same-id'));
    state.queueNext.set('s', 'old-cursor');
    state.communications.set('same-id', {
      id: 'same-id',
      session_id: 's',
      source: { session_id: 'source', message_id: 'source-message', part_id: null },
      queue: { kind: 'queued' },
      created_at: '',
      text: 'old',
    });
    state.resetInstance();
    expect(state.messages.size).toBe(0);
    expect(state.communications.size).toBe(0);
    expect(state.queueNext.size).toBe(0);
  });
  it('releases evicted ranges and publishes the gap while protecting a reader', () => {
    const state = new Projection();
    const released: string[] = [],
      changed: string[] = [];
    state.releaseRange = (_, id) => released.push(id);
    state.trimmed = (ids) => changed.push(...ids);
    for (let i = 0; i < 241; i++) {
      const message = input(String(i));
      state.put(message);
      state.ranges.set(String(i), {
        sessionId: 's',
        range: {
          range_id: String(i),
          branch_id: 'b',
          path_head: String(i),
          start_depth: i,
          message_ids: [message.id],
          before: null,
          after: null,
        },
      });
    }
    const reader = state.reader();
    reader.use('s', ['0']);
    state.trim();
    expect(state.messages.has('0')).toBe(true);
    expect(state.messages.has('1')).toBe(false);
    expect(released).not.toContain('0');
    expect(changed).toContain('s');
    reader.release();
  });
  it('retains unchanged part identities across refreshed snapshots', () => {
    const state = new Projection(),
      original = input('in');
    state.put(original);
    state.install(snapshot(structuredClone([original])));
    expect(state.messages.get('in')?.parts[0]).toBe(original.parts[0]);
  });
  it('replaces the complete message to remove temporary tails', () => {
    const state = new Projection(),
      message = output();
    state.put({
      ...message,
      parts: [
        ...message.parts,
        { id: 'temporary', position: 0, durability: 'confirmed', body: { kind: 'text', text: 'retry me' } },
      ],
    });
    state.put(message);
    expect(state.messages.get('out')?.parts).toEqual(message.parts);
    state.put({
      ...message,
      execution: { kind: 'finished', started_at: '', finished_at: '', result: { kind: 'cancelled' }, usage },
    });
    state.put({ ...message, parts: [] });
    expect(state.messages.get('out')?.execution?.kind).toBe('finished');
  });
  it('does not revive claimed, consumed or withdrawn inputs from an old pending page', () => {
    for (const queue of [
      { kind: 'claimed', by: 'out' },
      { kind: 'consumed', by: { session_id: 's', message_id: 'out', part_id: 'tool' } },
      { kind: 'withdrawn', at: '' },
    ] as const) {
      const state = new Projection(),
        message = { ...input('in'), queue };
      state.put(message);
      state.put(input('in'));
      expect(state.messages.get('in')?.queue).toEqual(queue);
    }
  });
  it('purges deleted sessions while retaining messages delivered to other sessions', () => {
    const state = new Projection(),
      delivered = { ...input('delivered'), session_id: 'other' };
    state.put(input('deleted'));
    state.put(delivered);
    state.apply({ kind: 'session_deleted', session_id: 's' });
    expect([...state.messages.values()]).toEqual([delivered]);
  });
  it('orders the selected path by parent identity and keeps equal text distinct', () => {
    const state = new Projection();
    state.sessions.set('s', { id: 's', selected_branch_id: 'b' } as Session);
    state.branches.set('b', { id: 'b', session_id: 's', fork_message_id: null, head_message_id: 'b' });
    state.put({ ...input('b'), parent_id: 'a', queue: { kind: 'claimed', by: 'out' } });
    state.put({ ...input('a'), queue: { kind: 'claimed', by: 'out' } });
    state.put(input('queued-b', '9007199254740993'));
    state.put(input('queued-a', '9007199254740992'));
    expect(state.history('s').map((m) => m.id)).toEqual(['a', 'b']);
    expect(state.queued('s').map((m) => m.id)).toEqual(['queued-a', 'queued-b']);
  });
  it('keeps shared history when changing branch cursors', () => {
    const state = new Projection();
    state.put(input('prefix'));
    state.put({ ...input('old'), parent_id: 'prefix' });
    state.install({
      ...snapshot([{ ...input('new'), parent_id: 'prefix' }]),
      sessions: [{ id: 's', selected_branch_id: 'new-branch' } as Session],
      branches: [{ id: 'new-branch', session_id: 's', fork_message_id: 'prefix', head_message_id: 'new' }],
    });
    expect(state.history('s').map((m) => m.id)).toEqual(['prefix', 'new']);
    expect(state.messages.has('old')).toBe(true);
  });
  it('removes queued inputs absent from the selected branch snapshot after reconnect', () => {
    const state = new Projection();
    state.sessions.set('s', { id: 's', selected_branch_id: 'b' } as Session);
    const history = {
      ...output(),
      execution: { kind: 'finished', started_at: '', finished_at: '', result: { kind: 'yielded' }, usage },
    } as Message;
    const retained = input('still-queued');
    const otherBranch = { ...input('other-branch'), branch_id: 'other' };
    const otherSession = { ...input('other-session'), session_id: 'other' };
    for (const message of [history, retained, otherBranch, otherSession, input('withdrawn-offline')])
      state.put(message);
    const part = state.messages.get('out')!.parts[0];
    state.install({
      ...snapshot(structuredClone([history, retained])),
      sessions: [{ id: 's', selected_branch_id: 'b' } as Session],
    });
    expect(state.queued('s').map((message) => message.id)).toEqual(['still-queued']);
    expect(state.messages.has('withdrawn-offline')).toBe(false);
    expect(state.messages.get('out')!.parts[0]).toBe(part);
    expect(state.messages.get('other-branch')).toBe(otherBranch);
    expect(state.messages.get('other-session')).toBe(otherSession);
  });
  it('cleans an empty selected queue without clearing the previous branch queue', () => {
    const state = new Projection();
    state.sessions.set('s', { id: 's', selected_branch_id: 'b' } as Session);
    state.put(input('old-branch-queued'));
    state.put({ ...input('withdrawn-on-new-branch'), branch_id: 'new' });
    state.install({
      ...snapshot([]),
      sessions: [{ id: 's', selected_branch_id: 'new' } as Session],
    });
    expect(state.queued('s')).toEqual([]);
    expect(state.messages.has('old-branch-queued')).toBe(true);
    expect(state.messages.has('withdrawn-on-new-branch')).toBe(false);
  });
  it('updates one message without serializing unrelated history', () => {
    const state = new Projection();
    for (let i = 0; i < 600; i++) state.put(input(String(i)));
    Object.defineProperty(state.messages.get('599')!, 'toJSON', {
      value: () => {
        throw new Error('history reserialized');
      },
    });
    for (let i = 0; i < 50; i++)
      state.apply({
        kind: 'message_baseline',
        range_id: 'test-range',
        message: {
          ...output(),
          overview: { ...output().overview, outside: ['stream'] },
          parts: [
            { id: 'stream', position: 0, durability: 'temporary', body: { kind: 'text', text: String(i) } },
          ],
        },
      });
    expect(state.messages.get('out')?.parts[0].body).toEqual({ kind: 'text', text: '49' });
    expect(state.messages.size).toBe(601);
  });
});

describe('history ordering across observations', () => {
  const path = (length: number): Message[] =>
    Array.from({ length }, (_, index) => ({
      ...input(`m${index}`),
      parent_id: index ? `m${index - 1}` : null,
      role: index % 2 ? 'assistant' : 'user',
      queue: index % 2 ? null : { kind: 'claimed', by: `m${index + 1}` },
      queue_order: index % 2 ? null : String(index),
      execution: null,
    }));
  const select = (state: Projection, head: Message) => {
    state.sessions.set('s', { id: 's', selected_branch_id: 'b' } as Session);
    state.branches.set('b', { id: 'b', session_id: 's', fork_message_id: null, head_message_id: head.id });
  };
  const page = (state: Projection, messages: Message[], start: number, end: number) => {
    const slice = messages.slice(start, end);
    state.page('s', {
      kind: 'history',
      messages: slice,
      range: {
        range_id: `page-${start}-${end}`,
        branch_id: 'b',
        path_head: messages.at(-1)!.id,
        start_depth: start,
        message_ids: slice.map((message) => message.id),
        before: start ? slice[0].id : null,
        after: end < messages.length ? slice.at(-1)!.id : null,
      },
    });
  };
  const live = (state: Projection, messages: Message[]) => {
    for (const message of messages)
      state.apply({ kind: 'message_baseline', range_id: `live-${message.id}`, message });
  };

  it.each([21, 22])('keeps cached ancestors before a recent 20-message snapshot (%i total)', (length) => {
    const state = new Projection(),
      messages = path(length);
    select(state, messages.at(-1)!);
    live(state, messages);
    expect(state.history('s').map((message) => message.id)).toEqual(messages.map((message) => message.id));
    state.releaseObservation('s');
    const recent = messages.slice(-20);
    state.install({
      ...snapshot(recent),
      history: {
        range_id: 'return-page',
        branch_id: 'b',
        path_head: messages.at(-1)!.id,
        start_depth: length - recent.length,
        message_ids: recent.map((message) => message.id),
        before: recent[0].id,
        after: null,
      },
    });
    expect(state.history('s').map((message) => message.id)).toEqual(messages.map((message) => message.id));
  });

  it('anchors cached ancestors and live successors while preserving separate history pages', () => {
    const state = new Projection(),
      messages = path(12);
    select(state, messages.at(-1)!);
    page(state, messages, 0, 2);
    page(state, messages, 8, 10);
    live(state, [...messages.slice(6, 8), ...messages.slice(10)]);
    const expected = [...messages.slice(0, 2), ...messages.slice(6)];
    expect(state.history('s').map((message) => message.id)).toEqual(expected.map((message) => message.id));
    expect(state.gapBefore('s', 'm6')).toBe('m6');
    expect(state.gapBefore('s', 'm8')).toBeNull();
    const retained = state.history('s');
    page(state, messages, 2, 6);
    expect(state.history('s').map((message) => message.id)).toEqual(messages.map((message) => message.id));
    expect(state.gapBefore('s', 'm6')).toBeNull();
    for (const message of retained) expect(state.messages.get(message.id)).toBe(message);
  });

  it('keeps an unanchored live tail after older pages without filling a missing link', () => {
    const state = new Projection(),
      messages = path(12);
    select(state, messages.at(-1)!);
    page(state, messages, 0, 2);
    live(state, messages.slice(8));
    const ids = () => state.history('s').map((message) => message.id);
    const expected = [...messages.slice(0, 2), ...messages.slice(8)].map((message) => message.id);
    expect(ids()).toEqual(expected);
    expect(state.gapBefore('s', 'm8')).toBe('m8');
    page(state, messages, 9, 12);
    expect(ids()).toEqual(expected);
    page(state, messages, 2, 8);
    expect(ids()).toEqual(messages.map((message) => message.id));
  });

  it('ignores the previous branch pages but retains shared ancestors on a new branch', () => {
    const state = new Projection(),
      messages = path(6);
    select(state, messages.at(-1)!);
    page(state, messages, 0, messages.length);
    const fork = { ...input('fork'), branch_id: 'fork-branch', parent_id: 'm1', queue: null };
    live(state, [fork]);
    state.apply({
      kind: 'branch',
      branch: { id: 'fork-branch', session_id: 's', fork_message_id: 'm1', head_message_id: fork.id },
    });
    state.apply({ kind: 'session', view: { id: 's', selected_branch_id: 'fork-branch' } as Session });
    expect(state.history('s').map((message) => message.id)).toEqual(['m0', 'm1', 'fork']);
    expect(state.messages.has('m5')).toBe(true);
  });
});

describe('bounded process facts and readers', () => {
  const part = (id: string, position: number, durability: 'temporary' | 'confirmed' = 'confirmed') => ({
    id,
    position,
    durability,
    body: { kind: 'text' as const, text: id },
  });
  const message = (running = false): Message => ({
    ...output(),
    overview: { ...output().overview, outside: ['answer'], process_count: 100 },
    parts: [part('answer', 100, running ? 'temporary' : 'confirmed')],
    execution: running
      ? output().execution
      : {
          kind: 'finished',
          started_at: '',
          finished_at: '',
          usage,
          result: { kind: 'stopped', reason: 'end_turn' },
        },
  });
  const page = (range: string, parts: Message['parts']): import('./protocol').ReadPage => ({
    kind: 'process',
    range: {
      range_id: range,
      session_id: 's',
      message_id: 'out',
      start: parts[0].position,
      end: parts.at(-1)!.position + 1,
      before: null,
      after: null,
    },
    parts,
  });
  it('merges overlapping pages by identity and retains confirmed body objects', () => {
    const state = new Projection();
    state.put(message());
    const original = part('step', 0);
    state.page('s', page('one', [original]));
    state.page('s', page('two', [structuredClone(original)]));
    expect(state.messages.get('out')!.parts.map((part) => part.id)).toEqual(['step', 'answer']);
    expect(state.messages.get('out')!.parts[0]).toBe(original);
    expect(state.processPages('out')).toHaveLength(1);
  });
  it('releases shared process demand after its final pane closes and drops temporary pages', () => {
    const state = new Projection();
    const releases: string[] = [];
    state.releaseRange = (_, range) => releases.push(range);
    state.put(message(true));
    const one = state.reader(),
      two = state.reader();
    one.process('s', 'out');
    two.process('s', 'out');
    state.page('s', page('live', [part('step', 0, 'temporary')]));
    one.release();
    expect(releases).toEqual([]);
    expect(state.processPages('out')[0].watched).toBe(true);
    two.release();
    expect(releases).toEqual(['live']);
    expect(state.processPages('out')).toEqual([]);
    expect(state.messages.get('out')!.parts.map((part) => part.id)).toEqual(['answer']);
  });
  it('keeps a known process body for another pane while its baseline is still pending', () => {
    const state = new Projection();
    state.put(message(true));
    const one = state.reader(),
      two = state.reader();
    one.process('s', 'out');
    two.process('s', 'out');
    state.apply({
      kind: 'message_update',
      update: {
        session_id: 's',
        message_id: 'out',
        state: null,
        overview: { ...message(true).overview, outside: ['next'] },
        parts: [part('next', 101, 'temporary')],
        operations: [],
      },
    });
    one.use('s', []);
    expect(state.messages.get('out')!.parts.map((part) => part.id)).toEqual(['answer', 'next']);
    one.process('s', 'out');
    one.release();
    expect(state.messages.get('out')!.parts.map((part) => part.id)).toEqual(['answer', 'next']);
    two.release();
    expect(state.messages.get('out')!.parts.map((part) => part.id)).toEqual(['next']);
  });
  it('keeps immutable cached pages after collapse without retaining a live lease', () => {
    const state = new Projection();
    const releases: string[] = [];
    state.releaseRange = (_, range) => releases.push(range);
    state.put(message());
    const reader = state.reader();
    reader.process('s', 'out');
    const original = part('step', 0);
    state.page('s', page('completed', [original]));
    reader.release();
    expect(releases).toEqual(['completed']);
    expect(state.processPages('out')[0].watched).toBe(false);
    reader.process('s', 'out');
    expect(state.messages.get('out')!.parts[0]).toBe(original);
    reader.release();
  });
  it('confirms loaded bodies without fetching and revokes removed identities', () => {
    const state = new Projection();
    state.put(message(true));
    const reader = state.reader();
    reader.process('s', 'out');
    state.page('s', page('live', [part('keep', 0, 'temporary'), part('revoke', 1, 'temporary')]));
    state.apply({
      kind: 'message_update',
      update: {
        session_id: 's',
        message_id: 'out',
        state: null,
        overview: null,
        parts: [],
        operations: [
          { kind: 'confirm', part_ids: ['keep'] },
          { kind: 'remove', part_ids: ['revoke'] },
        ],
      },
    });
    expect(state.messages.get('out')!.parts[0].durability).toBe('confirmed');
    expect(state.processPages('out')[0].ids).toEqual(new Set(['keep', 'answer']));
    expect(state.messages.get('out')!.parts.some((part) => part.id === 'revoke')).toBe(false);
    reader.release();
  });
  it('invalidates running ranges on disconnect and preserves immutable completed pages', () => {
    const state = new Projection();
    const reader = state.reader();
    state.put(message(true));
    reader.process('s', 'out');
    state.page('s', page('running', [part('stale', 0, 'temporary')]));
    state.releaseObservation('s');
    expect(state.processPages('out')).toEqual([]);
    state.put(message());
    expect(state.messages.get('out')!.parts.map((part) => part.id)).toEqual(['answer']);
    state.page('s', page('completed', [part('confirmed', 0)]));
    const saved = state.messages.get('out')!.parts[0];
    state.releaseObservation('s');
    expect(state.processPages('out')).toHaveLength(1);
    expect(state.processPages('out')[0].watched).toBe(false);
    expect(state.messages.get('out')!.parts[0]).toBe(saved);
    reader.release();
  });
  it('reconciles a reconnect baseline without reviving a revoked visible tail', () => {
    const state = new Projection();
    const reader = state.reader();
    state.put(message(true));
    reader.process('s', 'out');
    const confirmed = part('confirmed', 0);
    state.page('s', page('live', [confirmed, part('revoked-process', 1, 'temporary')]));
    state.releaseObservation('s');
    const replacement = part('replacement', 2, 'temporary');
    state.install(
      snapshot([
        {
          ...message(true),
          overview: { ...message(true).overview, outside: [replacement.id] },
          parts: [replacement],
        },
      ]),
    );
    const loaded = state.messages.get('out')!.parts;
    expect(loaded.map((part) => part.id)).toEqual(['confirmed', 'replacement']);
    expect(loaded[0]).toBe(confirmed);
    expect(state.processPages('out')[0].ids).toEqual(new Set(['confirmed']));
    reader.release();
  });
  it.each([20, 70])('clears a recovered continuation with a terminal page starting at %i', (start) => {
    const state = new Projection();
    const reader = state.reader();
    state.put(message(true));
    reader.process('s', 'out');
    const parts = Array.from({ length: 70 }, (_, i) => part(`step-${i}`, i));
    state.page('s', page('live', parts));
    state.releaseObservation('s');
    expect(processGaps(state.processPages('out'))).toHaveLength(1);
    state.page('s', {
      kind: 'process',
      range: { ...state.processPages('out')[0].range, range_id: 'terminal', start, after: null },
      parts: parts.slice(start),
    });
    expect(processGaps(state.processPages('out'))).toEqual([]);
    expect(state.processPages('out').every((entry) => entry.range.after === null)).toBe(true);
    reader.release();
  });
  it.each([
    [20, 0],
    [0, 20],
  ])(
    'replaces an old terminal edge starting at %i with a fresh continuation starting at %i',
    (oldStart, newStart) => {
      const state = new Projection();
      const reader = state.reader();
      state.put(message());
      reader.process('s', 'out');
      const parts = Array.from({ length: 70 }, (_, i) => part(`step-${i}`, i));
      state.page('s', page('cached-terminal', parts.slice(oldStart)));
      reader.use('s', ['out']);
      reader.process('s', 'out');
      const continuation = {
        session_id: 's',
        message_id: 'out',
        part_id: 'step-69',
        confirmed_through: null,
      };
      const fresh = page('fresh', parts.slice(newStart));
      if (fresh.kind !== 'process') throw new Error('Expected a process page');
      fresh.range.after = continuation;
      state.page('s', fresh);
      expect(processGaps(state.processPages('out'))).toEqual([{ position: 70, cursor: continuation }]);
      expect(state.processPages('out').every((entry) => entry.range.after === continuation)).toBe(true);
      if (newStart <= oldStart)
        expect(state.processPages('out').map((entry) => entry.range.range_id)).toEqual(['fresh']);
      reader.release();
    },
  );
  it('evicts unused process pages while a reader protects the overview', () => {
    const state = new Projection();
    state.put(message());
    const reader = state.reader();
    reader.use('s', ['out']);
    for (let i = 0; i < 98; i++) state.page('s', page(String(i), [part(`step-${i}`, i)]));
    state.trim();
    expect(state.processPages('out')).toHaveLength(96);
    expect(state.messages.get('out')!.parts.some((part) => part.id === 'step-0')).toBe(false);
    expect(state.messages.get('out')!.parts.some((part) => part.id === 'answer')).toBe(true);
    reader.release();
  });
});
