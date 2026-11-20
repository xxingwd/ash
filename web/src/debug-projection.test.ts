import { describe, expect, it } from 'vite-plus/test';
import { Projection } from './state';
import type { ItemDetail, ItemOverview, ReadPage, TurnView } from './protocol';

const item = (durability: ItemOverview['durability'], text: string): ItemOverview => ({
  id: 'i',
  turn_id: 't',
  position: 0,
  durability,
  body: { kind: 'context', text },
});
const detail = (durability: ItemDetail['durability'], text: string): ItemDetail => ({
  id: 'i',
  turn_id: 't',
  position: 0,
  durability,
  body: { kind: 'reasoning', text, elapsed_seconds: 0 },
});
const page = (value: ItemOverview): ReadPage => ({
  kind: 'debug_items',
  page: {
    range: { range_id: 'debug', session_id: 's', turn_id: 't', start: 0, end: 1, before: null, after: null },
    items: [value],
  },
});

describe('fixed debug projection', () => {
  it('leaves scoped index facts with the Debug reader', () => {
    const facts = new Projection();
    const live: TurnView = {
      id: 't',
      session_id: 's',
      branch_id: 'b',
      created_at: '',
      state: { kind: 'pending', first_item: 'i' },
      has_output: false,
    };
    facts.turns.set('t', live);
    facts.page('s', {
      kind: 'debug_turns',
      page: {
        branch_id: null,
        before: null,
        turns: ['t', 'detached'].map((id) => ({
          turn: { ...live, id, state: { kind: 'withdrawn', first_item: 'i', at: '' } },
          input: item('confirmed', 'fixed input'),
          stats: { coverage: 'loaded', tool_calls: 0, edited_files: 0 },
          item_count: 1,
          visible_end: null,
        })),
      },
    });

    expect(facts.turns.get('t')).toBe(live);
    expect(facts.turns.has('detached')).toBe(false);
    expect(facts.items.has('i')).toBe(false);
  });
  it('accepts confirmed persisted facts over an earlier temporary observation', () => {
    const facts = new Projection();
    facts.apply({
      kind: 'item_update',
      update: { session_id: 's', turn_id: 't', item: item('temporary', 'partial') },
    });
    facts.page('s', page(item('confirmed', 'complete')));
    expect(facts.items.get('i')).toEqual(item('confirmed', 'complete'));
  });
  it('does not let an old debug page or temporary response replace a confirmed item', () => {
    const facts = new Projection(),
      confirmed = item('confirmed', 'complete');
    facts.apply({ kind: 'item_update', update: { session_id: 's', turn_id: 't', item: confirmed } });
    facts.page('s', page(item('temporary', 'partial')));
    facts.page('s', page(item('confirmed', 'old')));
    expect(facts.items.get('i')).toBe(confirmed);
  });
  it('ignores temporary debug detail and shares confirmed detail across fixed readers', () => {
    const facts = new Projection(),
      first = facts.retainFixedDetail('i'),
      second = facts.retainFixedDetail('i');
    facts.page('s', { kind: 'debug_item_detail', detail: detail('temporary', 'partial') });
    expect(facts.details.has('i')).toBe(false);
    facts.page('s', { kind: 'debug_item_detail', detail: detail('confirmed', 'complete') });
    first();
    expect(facts.details.get('i')).toEqual(detail('confirmed', 'complete'));
    second();
    expect(facts.details.has('i')).toBe(false);
  });
  it('does not replace a live confirmed detail with a late fixed response', () => {
    const facts = new Projection();
    facts.page('s', { kind: 'item_detail', range_id: 'live', detail: detail('confirmed', 'current') });
    const release = facts.retainFixedDetail('i');
    facts.page('s', { kind: 'debug_item_detail', detail: detail('confirmed', 'old') });
    release();
    expect(facts.details.get('i')).toEqual(detail('confirmed', 'current'));
    facts.releaseDetail('live');
    expect(facts.details.has('i')).toBe(false);
  });
});
