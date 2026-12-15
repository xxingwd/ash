import type { SessionSummary } from './session-wire';
import { compareTimestamps } from './time';

/** Server timestamps are fixed-width UTC ISO strings, so lexical order is chronological. */
export function recentActivityOrder(
  a: Pick<SessionSummary, 'id' | 'updated_at'>,
  b: Pick<SessionSummary, 'id' | 'updated_at'>,
) {
  return compareTimestamps(b.updated_at, a.updated_at) || a.id.localeCompare(b.id);
}

/** Information-panel Agent trees keep creation order while execution progresses. */
export function creationOrder(
  a: Pick<SessionSummary, 'id' | 'created_at'>,
  b: Pick<SessionSummary, 'id' | 'created_at'>,
) {
  return compareTimestamps(a.created_at, b.created_at) || a.id.localeCompare(b.id);
}
