import type { ItemCursor, ItemOverview, TimelineRow } from './protocol';

/** Directory rows locate content; the shared Item projection owns its overview. */
export type DirectoryRow = { kind: 'item'; cursor: ItemCursor } | Extract<TimelineRow, { kind: 'group' }>;

export function itemCursor(item: ItemOverview): ItemCursor {
  return { turn_id: item.turn_id, item_id: item.id, position: item.position };
}

/** A loaded preview can stand in for the folded assistant tail. */
export function isAssistantText(item: ItemOverview): boolean {
  const { body } = item;
  return (
    body.kind === 'message' &&
    body.source.kind === 'assistant' &&
    (body.has_detail || body.content.some((part) => part.kind === 'text'))
  );
}

export function timelineStart(row: DirectoryRow): ItemCursor {
  return row.kind === 'group' ? row.start : row.cursor;
}

export function timelineEnd(row: DirectoryRow): ItemCursor {
  return row.kind === 'group' ? row.end : row.cursor;
}

/** Directory identity is derived; the actual content remains keyed by ItemId. */
export function sameTimeline(a: readonly DirectoryRow[], b: readonly DirectoryRow[]): boolean {
  return (
    a.length === b.length &&
    a.every((row, index) => {
      const next = b[index];
      if (
        row.kind !== next.kind ||
        timelineId(row) !== timelineId(next) ||
        timelineStart(row).position !== timelineStart(next).position
      )
        return false;
      if (row.kind === 'item' || next.kind === 'item') return true;
      return (
        row.end.item_id === next.end.item_id &&
        row.end.position === next.end.position &&
        row.item_count === next.item_count &&
        row.active === next.active &&
        row.tool_preview?.name === next.tool_preview?.name &&
        row.tool_preview?.description === next.tool_preview?.description &&
        row.tool_preview?.phase === next.tool_preview?.phase &&
        row.failed === next.failed &&
        row.stats.tool_calls === next.stats.tool_calls &&
        row.stats.edited_files === next.stats.edited_files &&
        row.stats.coverage === next.stats.coverage
      );
    })
  );
}

export type TimelineEntry = DirectoryRow & { id: string };

/** UI disclosures inherit overlapping groups; SQL boundaries never become content identity. */
export function reconcileTimeline(
  rows: readonly DirectoryRow[],
  previous: readonly TimelineEntry[],
  preferred: ReadonlySet<string>,
): TimelineEntry[] {
  const used = new Set(rows.filter((row) => row.kind === 'item').map(timelineId));
  const reserved = new Set(previous.map((row) => row.id));
  return rows.map((row) => {
    if (row.kind === 'item') return { ...row, id: row.cursor.item_id };
    const candidates = previous.filter(
      (old) =>
        old.kind === 'group' &&
        !used.has(old.id) &&
        old.start.position <= row.end.position &&
        row.start.position <= old.end.position,
    );
    const inherited =
      candidates.find((old) => preferred.has(old.id)) ??
      candidates.find((old) => old.kind === 'group' && old.active) ??
      candidates[0];
    let id = inherited?.id ?? timelineId(row);
    if (!inherited)
      for (let suffix = 2; used.has(id) || reserved.has(id); suffix++) id = `${timelineId(row)}~${suffix}`;
    used.add(id);
    return { ...row, id };
  });
}

export function timelineId(row: DirectoryRow): string {
  return row.kind === 'group' ? `group:${row.start.item_id}` : row.cursor.item_id;
}
