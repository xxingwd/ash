import { describe, expect, it, vi } from 'vite-plus/test';
import { Projection } from './state';
import type { Change, ReadPage, Snapshot } from './protocol';

const detail = {
  id: 'item',
  turn_id: 'turn',
  position: 1,
  durability: 'temporary',
  body: {
    kind: 'message',
    source: { kind: 'assistant' },
    content: [{ kind: 'text', text: 'a😀', truncated: false }],
    submission: null,
    reply_to: null,
  },
};
const page = { kind: 'item_detail', range_id: 'lease', detail } as unknown as ReadPage;
const append = (offset: number): Change =>
  ({
    kind: 'item_detail_update',
    session_id: 'session',
    turn_id: 'turn',
    item_id: 'item',
    operation: { kind: 'text_append', content_index: 0, utf16_offset: offset, text: 'b' },
  }) as unknown as Change;

describe('Turn and Item projection', () => {
  it('applies detail appends using UTF-16 offsets and requests recovery on a gap', () => {
    const facts = new Projection();
    const invalid = vi.fn();
    facts.invalid = invalid;
    facts.page('session', page);
    facts.apply(append(3));
    expect(facts.details.get('item')?.body).toMatchObject({ content: [{ text: 'a😀b' }] });
    facts.apply(append(2));
    expect(invalid).toHaveBeenCalledWith('session', 'session', 'item');
    expect(facts.details.get('item')?.body).toMatchObject({ content: [{ text: 'a😀b' }] });
  });
  it('keeps a reader-protected item while releasing cold item pages', () => {
    const facts = new Projection();
    const released = vi.fn();
    facts.releaseRange = released;
    const demand = facts.reader();
    demand.use('session', ['i0']);
    const turn = {
      id: 'turn',
      session_id: 'session',
      branch_id: 'branch',
      created_at: '',
      state: { kind: 'finished' },
    };
    facts.install({
      scope: { kind: 'session', session_id: 'session' },
      projects: [],
      sessions: [{ id: 'session', selected_branch_id: 'branch' }],
      branches: [],
      turns: [turn],
      items: [],
      history: null,
      queue_next: null,
      queue_range_id: null,
      communications: { entries: [], before: null },
    } as unknown as Snapshot);
    for (let index = 0; index < 97; index++) {
      const id = `i${index}`;
      facts.page(
        'session',
        {
          kind: 'items',
          page: {
            range: {
              range_id: `r${index}`,
              session_id: 'session',
              turn_id: 'turn',
              start: index,
              end: index + 1,
              before: null,
              after: null,
            },
            items: [
              {
                id,
                turn_id: 'turn',
                position: index,
                durability: 'confirmed',
                body: { kind: 'context', text: id },
              },
            ],
          },
        } as unknown as ReadPage,
        'branch',
      );
    }
    facts.trim();
    expect(facts.items.has('i0')).toBe(true);
    expect(facts.items.has('i1')).toBe(false);
    expect(released).toHaveBeenCalledWith('session', 'r1');
    demand.release();
  });
  it('does not expose a cached suffix past a branch endpoint', () => {
    const facts = new Projection();
    const items = ['a', 'b', 'c'].map((id, position) => ({
      id,
      turn_id: 'turn',
      position,
      durability: 'confirmed',
      body: { kind: 'context', text: id },
    }));
    facts.install({
      scope: { kind: 'session', session_id: 'session' },
      projects: [],
      sessions: [{ id: 'session', selected_branch_id: 'branch' }],
      branches: [],
      turns: [{ id: 'turn', session_id: 'session' }],
      items,
      history: {
        range_id: 'history',
        branch_id: 'branch',
        turn_ids: ['turn'],
        visible_ends: [{ kind: 'through_item', turn_id: 'turn', item_id: 'b' }],
      },
      queue_next: null,
      queue_range_id: null,
      communications: { entries: [], before: null },
    } as unknown as Snapshot);
    // Only a and b belong to the branch history; c was already cached by another branch.
    facts.ranges.get('history')!.ids.delete('c');
    facts.page(
      'session',
      {
        kind: 'items',
        page: {
          range: {
            range_id: 'items',
            session_id: 'session',
            turn_id: 'turn',
            start: 0,
            end: 3,
            before: null,
            after: null,
          },
          items,
        },
      } as unknown as ReadPage,
      'branch',
    );
    expect(facts.visibleItemsFor('session', 'branch', 'turn').map((item) => item.id)).toEqual(['a', 'b']);
    expect(facts.visibleItemsFor('session', 'other', 'turn')).toEqual([]);
  });
  it('joins disjoint history pages by parent instead of self-referencing boundaries', () => {
    const facts = new Projection();
    facts.install({
      scope: { kind: 'session', session_id: 'session' },
      projects: [],
      sessions: [{ id: 'session', selected_branch_id: 'branch' }],
      branches: [],
      turns: [],
      items: [],
      history: null,
      queue_next: null,
      queue_range_id: null,
      communications: { entries: [], before: null },
    } as unknown as Snapshot);
    const turn = (id: string, parent: string | null, created_at: string) => ({
      id,
      session_id: 'session',
      branch_id: 'branch',
      created_at,
      state: { kind: 'finished', parent: parent ? { kind: 'end_of_turn', turn_id: parent } : null },
    });
    const history = (id: string, value: ReturnType<typeof turn>) =>
      ({
        kind: 'history',
        page: {
          range: {
            range_id: id,
            branch_id: 'branch',
            turn_ids: [value.id],
            visible_ends: [{ kind: 'end_of_turn', turn_id: value.id }],
            before: value.id,
            after: value.id,
          },
          turns: [value],
          items: [],
        },
      }) as unknown as ReadPage;
    facts.page('session', history('new', turn('new', 'old', '1')));
    facts.page('session', history('old', turn('old', null, '2')));
    expect(facts.history('session').map((value) => value.id)).toEqual(['old', 'new']);
  });
  it('discards range proofs when the observation ends', () => {
    const facts = new Projection();
    facts.install({
      scope: { kind: 'session', session_id: 'session' },
      projects: [],
      sessions: [{ id: 'session', selected_branch_id: 'branch' }],
      branches: [],
      turns: [{ id: 'turn', session_id: 'session', state: { kind: 'finished', parent: null } }],
      items: [{ id: 'item', turn_id: 'turn', position: 0 }],
      history: {
        range_id: 'history',
        branch_id: 'branch',
        turn_ids: ['turn'],
        visible_ends: [{ kind: 'end_of_turn', turn_id: 'turn' }],
      },
      queue_next: null,
      queue_range_id: null,
      communications: { entries: [], before: null },
    } as unknown as Snapshot);
    expect(facts.visibleItemsFor('session', 'branch', 'turn')).toHaveLength(1);
    facts.releaseObservation('session');
    expect(facts.history('session')).toEqual([]);
    expect(facts.visibleItemsFor('session', 'branch', 'turn')).toEqual([]);
  });
  it('removes both overview and detail when a temporary item is retracted', () => {
    const facts = new Projection();
    facts.page('session', page);
    facts.apply({
      kind: 'items_removed',
      session_id: 'session',
      turn_id: 'turn',
      item_ids: ['item'],
    } as unknown as Change);
    expect(facts.details.has('item')).toBe(false);
  });
});
