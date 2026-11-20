import { describe, expect, it, vi } from 'vite-plus/test';
import { Projection } from './state';
import { reconcileTimeline, sameTimeline, timelineId } from './timeline';
import type { ItemCursor, ItemOverview, ReadPage, Snapshot, TimelineRow } from './protocol';

const cursor = (id: string, position: number): ItemCursor => ({ turn_id: 'turn', item_id: id, position });
const group = (start: number, end: number): Extract<TimelineRow, { kind: 'group' }> => ({
  kind: 'group',
  start: cursor(`i${start}`, start),
  end: cursor(`i${end}`, end),
  item_count: end - start + 1,
  stats: { tool_calls: end - start + 1, edited_files: 0, coverage: 'complete' },
  active: false,
  failed: false,
});
const answer = (text: string): ItemOverview => ({
  id: 'answer',
  turn_id: 'turn',
  position: 11,
  durability: 'temporary',
  body: {
    kind: 'message',
    source: { kind: 'assistant' },
    submission: null,
    reply_to: null,
    content: [{ kind: 'text', text, truncated: false }],
    has_detail: false,
  },
});

function projection() {
  const facts = new Projection();
  facts.install({
    scope: { kind: 'session', session_id: 'session' },
    projects: [],
    branches: [],
    sessions: [{ id: 'session', selected_branch_id: 'branch' }],
    turns: [{ id: 'turn', session_id: 'session', state: { kind: 'finished' } }],
    items: [],
    history: null,
    queue_range_id: null,
    queue_next: null,
    communications: { entries: [], before: null },
  } as unknown as Snapshot);
  return facts;
}
function page(
  id: string,
  rows: TimelineRow[],
  before: ItemCursor | null = null,
  after: ItemCursor | null = null,
): ReadPage {
  const first = rows[0];
  const last = rows.at(-1);
  return {
    kind: 'timeline',
    page: {
      range: {
        range_id: id,
        session_id: 'session',
        turn_id: 'turn',
        start: first?.kind === 'group' ? first.start.position : (first?.item.position ?? 0),
        end: (last?.kind === 'group' ? last.end.position : (last?.item.position ?? 0)) + 1,
        before,
        after,
      },
      rows,
    },
  };
}

describe('server-owned timeline directory', () => {
  it('inherits the interacted group identity when the server merges consecutive intervals', () => {
    const initial = reconcileTimeline([group(1, 10), group(20, 30)], [], new Set());
    const merged = reconcileTimeline([group(1, 30)], initial, new Set(['group:i20']));
    expect(merged.map((row) => row.id)).toEqual(['group:i20']);
    expect(merged[0]).toMatchObject({ start: cursor('i1', 1), end: cursor('i30', 30) });
  });
  it('keeps directory topology independent of streamed text', () => {
    const facts = projection();
    const first = answer('first');
    facts.page('session', page('directory', [{ kind: 'item', item: first }]), 'branch');
    const rows = facts.timelineRows('session', 'turn');
    expect(rows).toEqual([{ kind: 'item', cursor: cursor('answer', 11) }]);
    const next = answer('first second');
    facts.apply({ kind: 'item_update', update: { session_id: 'session', turn_id: 'turn', item: next } });
    expect(facts.items.get('answer')).toBe(next);
    expect(sameTimeline(rows, facts.timelineRows('session', 'turn'))).toBe(true);
    expect(sameTimeline([group(1, 2)], [group(1, 3)])).toBe(false);
  });
  it('drops a revoked direct row without waiting for its directory to refresh', () => {
    const facts = projection();
    facts.page(
      'session',
      page('directory', [group(1, 10), { kind: 'item', item: answer('temporary output') }]),
      'branch',
    );
    facts.apply({ kind: 'items_removed', session_id: 'session', turn_id: 'turn', item_ids: ['answer'] });
    expect(facts.timelineRows('session', 'turn')).toEqual([group(1, 10)]);
  });
  it('keeps complete group summaries without inventing loaded members or detail demand', () => {
    const facts = projection();
    facts.page('session', page('directory', [group(1, 10000)]), 'branch');
    expect(facts.timelineRows('session', 'turn')).toEqual([group(1, 10000)]);
    expect(facts.items.size).toBe(0);
    expect(facts.itemRanges.size).toBe(0);
    expect(facts.detailRanges.size).toBe(0);
  });
  it('replaces a changed group by stable first-Item identity and releases its old directory lease', () => {
    const facts = projection();
    facts.releaseRange = vi.fn();
    facts.page('session', page('old', [group(1, 50)]), 'branch');
    facts.page('session', page('new', [group(1, 60)]), 'branch');
    expect(facts.timelineRows('session', 'turn').map(timelineId)).toEqual(['group:i1']);
    expect(facts.timelineRows('session', 'turn')).toEqual([group(1, 60)]);
    expect(facts.releaseRange).toHaveBeenCalledWith('session', 'old');
  });
  it('closes an empty earlier boundary without discarding the directory group at that boundary', () => {
    const facts = projection();
    facts.releaseRange = vi.fn();
    facts.page('session', page('directory', [group(1, 10)], cursor('i1', 1)), 'branch');
    facts.page(
      'session',
      {
        kind: 'timeline',
        page: {
          range: {
            range_id: 'empty-before',
            session_id: 'session',
            turn_id: 'turn',
            start: 1,
            end: 1,
            before: null,
            after: cursor('i1', 1),
          },
          rows: [],
        },
      },
      'branch',
    );
    expect(facts.timelineRows('session', 'turn')).toEqual([group(1, 10)]);
    expect(facts.timelinePages('session', 'turn')[0].range.before).toBeNull();
    expect(facts.releaseRange).toHaveBeenCalledWith('session', 'empty-before');
  });
  it('retains independently paged directory rows when the tail refreshes', () => {
    const facts = projection();
    facts.page('session', page('early', [group(1, 10)], null, cursor('i10', 10)), 'branch');
    facts.page('session', page('tail', [group(20, 30)], cursor('i20', 20)), 'branch');
    facts.page('session', page('new-tail', [group(20, 40)], cursor('i20', 20)), 'branch');
    expect(facts.timelineRows('session', 'turn')).toEqual([group(1, 10), group(20, 40)]);
  });
  it('does not turn a directory invalidation into a private detail or member query', () => {
    const facts = projection();
    facts.apply({ kind: 'timeline_changed', session_id: 'session', turn_id: 'turn' });
    expect(facts.timelineVersions.get('turn')).toBe(1);
    expect(facts.itemRanges.size).toBe(0);
    expect(facts.details.size).toBe(0);
  });
});
