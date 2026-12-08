import type { ScopeFacts } from './state';
import { describe, expect, it } from 'vite-plus/test';
import { SessionDirectory as Projection } from './state';
import { reconcileTimeline, sameTimeline, timelineId } from './timeline';
import type { ItemCursor, ItemOverview, TimelineRow } from './protocol';
type TestPage =
  | { kind: 'timeline'; page: import('./protocol').TimelinePage }
  | { kind: 'items'; page: import('./protocol').ItemPage };
function installPage(facts: Projection, session: string, page: TestPage, branch = 'b') {
  if (page.kind === 'timeline')
    facts.content(session).installTimeline(branch, page.page, facts.content(session).processStamp());
  else facts.content(session).installGroup(branch, page.page, facts.content(session).processStamp());
}

const cursor = (id: string, position: number): ItemCursor => ({ turn_id: 'turn', item_id: id, position });
const group = (start: number, end: number): Extract<TimelineRow, { kind: 'group' }> => ({
  kind: 'group',
  start: cursor(`i${start}`, start),
  end: cursor(`i${end}`, end),
  item_count: end - start + 1,
  stats: { tool_calls: end - start + 1, edited_files: 0, coverage: 'complete' },
  active: false,
  tool_preview: null,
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
  facts.installMetadata({
    scope: { kind: 'session', session_id: 'session' },
    projects: [],
    branches: [],
    sessions: [{ id: 'session', selected_branch_id: 'branch' }],
    turns: [{ id: 'turn', session_id: 'session', state: { kind: 'finished' } }],
    items: [],
    history: null,
  } as unknown as ScopeFacts);
  facts.content('session').observe();
  return facts;
}
function page(
  _id: string,
  rows: TimelineRow[],
  before: ItemCursor | null = null,
  after: ItemCursor | null = null,
): TestPage {
  const first = rows[0];
  const last = rows.at(-1);
  return {
    kind: 'timeline',
    page: {
      range: {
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
  it('refreshes a group when its current command phase changes', () => {
    const current = {
      ...group(1, 2),
      tool_preview: { name: 'bash', description: 'pwd', phase: 'preparing' },
    } as const;
    expect(sameTimeline([current], [{ ...current, tool_preview: { ...current.tool_preview } }])).toBe(true);
    expect(
      sameTimeline([current], [{ ...current, tool_preview: { ...current.tool_preview, phase: 'running' } }]),
    ).toBe(false);
  });
  it('inherits the interacted group identity when the server merges consecutive intervals', () => {
    const initial = reconcileTimeline([group(1, 10), group(20, 30)], [], new Set());
    const merged = reconcileTimeline([group(1, 30)], initial, new Set(['group:i20']));
    expect(merged.map((row) => row.id)).toEqual(['group:i20']);
    expect(merged[0]).toMatchObject({ start: cursor('i1', 1), end: cursor('i30', 30) });
  });
  it('keeps directory topology independent of streamed text', () => {
    const facts = projection();
    const first = answer('first');
    installPage(facts, 'session', page('directory', [{ kind: 'item', item: first }]), 'branch');
    const rows = facts.content('session').timelineRows('turn');
    expect(rows).toEqual([{ kind: 'item', cursor: cursor('answer', 11) }]);
    const next = answer('first second');
    facts.content('session').installItemOverviews([next]);
    expect(facts.content('session').items.get('answer')).toBe(next);
    expect(sameTimeline(rows, facts.content('session').timelineRows('turn'))).toBe(true);
    expect(sameTimeline([group(1, 2)], [group(1, 3)])).toBe(false);
  });
  it('drops a revoked direct row without waiting for its directory to refresh', () => {
    const facts = projection();
    installPage(
      facts,
      'session',
      page('directory', [group(1, 10), { kind: 'item', item: answer('temporary output') }]),
      'branch',
    );
    facts.apply({ kind: 'items_removed', session_id: 'session', turn_id: 'turn', item_ids: ['answer'] });
    expect(facts.content('session').timelineRows('turn')).toEqual([group(1, 10)]);
  });
  it('keeps complete group summaries without inventing loaded members or detail demand', () => {
    const facts = projection();
    installPage(facts, 'session', page('directory', [group(1, 10000)]), 'branch');
    expect(facts.content('session').timelineRows('turn')).toEqual([group(1, 10000)]);
    expect(facts.content('session').items.size).toBe(0);
    expect(facts.content('session').itemRanges.size).toBe(0);
  });
  it('replaces a changed group by stable first-Item identity and releases its old directory lease', () => {
    const facts = projection();
    installPage(facts, 'session', page('old', [group(1, 50)]), 'branch');
    installPage(facts, 'session', page('new', [group(1, 60)]), 'branch');
    expect(facts.content('session').timelineRows('turn').map(timelineId)).toEqual(['group:i1']);
    expect(facts.content('session').timelineRows('turn')).toEqual([group(1, 60)]);
  });
  it('closes an empty earlier boundary without discarding the directory group at that boundary', () => {
    const facts = projection();
    installPage(facts, 'session', page('directory', [group(1, 10)], cursor('i1', 1)), 'branch');
    installPage(
      facts,
      'session',
      {
        kind: 'timeline',
        page: {
          range: {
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
    expect(facts.content('session').timelineRows('turn')).toEqual([group(1, 10)]);
    expect(facts.content('session').timelinePages('turn')[0].range.before).toBeNull();
  });
  it('retains independently paged directory rows when the tail refreshes', () => {
    const facts = projection();
    installPage(facts, 'session', page('early', [group(1, 10)], null, cursor('i10', 10)), 'branch');
    installPage(facts, 'session', page('tail', [group(20, 30)], cursor('i20', 20)), 'branch');
    installPage(facts, 'session', page('new-tail', [group(20, 40)], cursor('i20', 20)), 'branch');
    expect(facts.content('session').timelineRows('turn')).toEqual([group(1, 10), group(20, 40)]);
  });
  it('does not turn a directory invalidation into a private detail or member query', () => {
    const facts = projection();
    facts.apply({ kind: 'timeline_changed', session_id: 'session', turn_id: 'turn' });
    expect(facts.content('session').timelineVersions.get('turn')).toBe(1);
    expect(facts.content('session').itemRanges.size).toBe(0);
  });
});
