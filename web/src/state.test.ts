import { describe, it, expect } from 'vitest';
import { Projection, orderedEntries } from './state';
import type { Entry, Preview, Turn, Snapshot } from './protocol';
const input = (id: string, seq: string): Entry => ({
  id,
  session_id: 's',
  created_at: '',
  discarded_at: null,
  body: {
    kind: 'input',
    source: { kind: 'user' },
    in_reply_to: null,
    input: { content: [{ kind: 'text', text: 'same' }] },
    queue_order: seq,
    processing: { kind: 'turn', turn_id: id, history_seq: seq },
  },
});
const preview: Preview = {
  session_id: 's',
  entry_id: 'out',
  turn_id: 't',
  text: 'preview',
  thought: '',
  tool: null,
  truncated: false,
};
const turn: Turn = {
  id: 't',
  session_id: 's',
  kind: 'input',
  started_at: '',
  result: { kind: 'cancelled' },
  confirmed_usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
};
describe('canonical projection', () => {
  it('preserves immutable entry identities across refreshed snapshots', () => {
    const state = new Projection();
    const original = input('input', '1');
    const output: Entry = {
      ...input('output', '2'),
      body: { kind: 'output', turn_id: 't', history_seq: '2', items: [{ kind: 'text', text: 'reply' }] },
    };
    state.put(original);
    state.put(output);
    state.install({
      scope: { kind: 'session', session_id: 's' },
      entries: structuredClone([original, output]),
      projects: [],
      sessions: [],
      turns: [],
      previews: [],
    });
    expect(state.entries.get('input')).toBe(original);
    expect(state.entries.get('output')).toBe(output);
    state.put({ ...original, discarded_at: '2026-10-19T00:00:00Z' });
    expect(state.entries.get('input')?.discarded_at).toBe('2026-10-19T00:00:00Z');
  });
  it('updates processing references while retaining unchanged facts', () => {
    const state = new Projection();
    const original = input('input', '1');
    const pending: Entry = {
      ...original,
      body: {
        ...(original.body as Extract<Entry['body'], { kind: 'input' }>),
        processing: { kind: 'pending' },
      },
    };
    state.put(pending);
    state.put(original);
    expect(state.entries.get('input')).toBe(original);
    const consumed: Entry = {
      ...original,
      body: {
        ...(original.body as Extract<Entry['body'], { kind: 'input' }>),
        processing: { kind: 'consumed_by', entry_id: 'output', tool_call_id: 'tool' },
      },
    };
    state.put(consumed);
    expect(state.entries.get('input')).toBe(consumed);
    state.put(structuredClone(consumed));
    expect(state.entries.get('input')).toBe(consumed);
  });
  it('purges deleted session facts while preserving messages delivered to another session', () => {
    const state = new Projection();
    state.put(input('deleted', '1'));
    const delivered = { ...input('delivered', '1'), session_id: 'other' };
    state.put(delivered);
    state.apply({ kind: 'turn', turn });
    state.apply({ kind: 'preview', preview: { ...preview, turn_id: 'active' } });
    state.apply({ kind: 'session_deleted', session_id: 's' });
    expect([...state.entries.values()]).toEqual([delivered]);
    expect(state.turns.size).toBe(0);
    expect(state.previews.size).toBe(0);
  });
  it('replaces a preview only by matching EntryId and removes unfinished previews on terminal', () => {
    const state = new Projection();
    state.apply({ kind: 'preview', preview });
    state.apply({ kind: 'entry', entry: input('other', '1') });
    expect(state.previews.has('out')).toBe(true);
    state.apply({
      kind: 'entry',
      entry: {
        ...input('out', '2'),
        body: {
          kind: 'output',
          turn_id: 't',
          history_seq: '2',
          items: [{ kind: 'text', text: 'confirmed' }],
        },
      },
    });
    expect(state.previews.size).toBe(0);
    state.apply({ kind: 'preview', preview: { ...preview, entry_id: 'unfinished' } });
    state.apply({ kind: 'turn', turn });
    expect(state.previews.size).toBe(0);
    state.apply({ kind: 'preview', preview: { ...preview, entry_id: 'late' } });
    expect(state.previews.size).toBe(0);
  });
  it('keeps repeated identical text as distinct identities and sorts decimal sequences exactly', () => {
    const entries = [input('a', '9007199254740993'), input('b', '9007199254740992')];
    expect(orderedEntries(entries, 's').map((e) => e.id)).toEqual(['b', 'a']);
  });
  it('keeps full facts from overlapping session snapshots', () => {
    const state = new Projection();
    state.put(input('old', '1'));
    const snapshot: Snapshot = {
      scope: { kind: 'session', session_id: 's' },
      entries: [input('old', '1'), input('new', '2')],
      projects: [],
      sessions: [],
      turns: [],
      previews: [],
    };
    state.install(snapshot);
    expect([...state.entries.keys()]).toEqual(['old', 'new']);
  });
  it('does not let an older pending page revive a claimed input', () => {
    const state = new Projection();
    const claimed = input('a', '1');
    state.put(claimed);
    state.put({
      ...claimed,
      body: {
        ...(claimed.body as Extract<Entry['body'], { kind: 'input' }>),
        processing: { kind: 'pending' },
      },
    });
    expect(state.entries.get('a')?.body).toEqual(claimed.body);
  });
  it('retains all entries without reserializing history for each preview', () => {
    const state = new Projection();
    for (let i = 0; i < 600; i++) state.put(input(String(i), String(i)));
    expect(state.entries.size).toBe(600);
    const entry = state.entries.get('599')!;
    Object.defineProperty(entry, 'toJSON', {
      value: () => {
        throw new Error('history was reserialized');
      },
    });
    for (let i = 0; i < 50; i++) state.apply({ kind: 'preview', preview: { ...preview, text: String(i) } });
    expect(state.previews.get('out')?.text).toBe('49');
  });
});
