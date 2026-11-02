import { describe, it, expect } from 'vitest';
import { Projection } from './state';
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
  mode: 'active',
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
