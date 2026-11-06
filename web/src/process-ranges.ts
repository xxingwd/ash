import type { ProcessCursor, ProcessRange } from './protocol';

/** Pages are ordered by start; equal edges share the latest cursor reconciled by Projection. */
export function processGaps(pages: readonly { range: ProcessRange }[]) {
  const gaps: { position: number; cursor: ProcessCursor }[] = [];
  let edge: ProcessRange | undefined;
  for (const { range } of pages) {
    if (edge && range.start > edge.end && edge.after) gaps.push({ position: edge.end, cursor: edge.after });
    if (!edge || range.end >= edge.end) edge = range;
  }
  if (edge?.after) gaps.push({ position: edge.end, cursor: edge.after });
  return gaps;
}
