import { describe, expect, it } from 'vite-plus/test';
import { SessionDirectory as Projection } from './state';
import type { ItemOverview, ItemPage } from './protocol';

const item = (durability: ItemOverview['durability'], text: string): ItemOverview => ({
  id: 'i',
  turn_id: 't',
  position: 0,
  durability,
  body: { kind: 'context', text },
});
const page = (value: ItemOverview): ItemPage => ({
  range: { session_id: 's', turn_id: 't', start: 0, end: 1, before: null, after: null },
  items: [value],
});

describe('fixed debug projection', () => {
  it('accepts confirmed persisted facts over an earlier temporary observation', () => {
    const facts = new Projection();
    facts.content('s').installItemOverviews([item('temporary', 'partial')]);
    facts.content('s').debugItems(page(item('confirmed', 'complete')));
    expect(facts.content('s').items.get('i')).toEqual(item('confirmed', 'complete'));
  });
  it('does not let an old debug page or temporary response replace a confirmed item', () => {
    const facts = new Projection(),
      confirmed = item('confirmed', 'complete');
    facts.reader().use('s', ['t']);
    facts.content('s').installItemOverviews([confirmed]);
    facts.content('s').debugItems(page(item('temporary', 'partial')));
    facts.content('s').debugItems(page(item('confirmed', 'old')));
    expect(facts.content('s').items.get('i')).toBe(confirmed);
  });
});
