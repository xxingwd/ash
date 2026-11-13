import { expect, it } from 'vite-plus/test';
import type { ProcessRange } from './protocol';
import { processGaps } from './process-ranges';

const page = (start: number, end: number, after: boolean) => ({
  range: {
    range_id: `${start}-${end}`,
    session_id: 's',
    message_id: 'm',
    start,
    end,
    before: null,
    after: after ? { session_id: 's', message_id: 'm', part_id: `p${end}`, confirmed_through: null } : null,
  } satisfies ProcessRange,
});

it('does not invent a trailing gap for a nested page inside a complete range', () => {
  expect(processGaps([page(0, 100, false), page(20, 30, true)])).toEqual([]);
});

it('accepts a terminal page at the same covered edge, including an empty page', () => {
  expect(processGaps([page(0, 70, true), page(20, 70, false)])).toEqual([]);
  expect(processGaps([page(0, 70, true), page(70, 70, false)])).toEqual([]);
});

it('keeps gaps between disconnected ranges and after their furthest edge', () => {
  const first = page(0, 20, true),
    nested = page(5, 10, true),
    last = page(40, 60, true);
  expect(processGaps([first, nested, last])).toEqual([
    { position: 20, cursor: first.range.after },
    { position: 60, cursor: last.range.after },
  ]);
});

it('merges adjacent and overlapping ranges without leaving internal gaps', () => {
  expect(processGaps([page(0, 20, true), page(20, 40, true), page(30, 60, false)])).toEqual([]);
});
