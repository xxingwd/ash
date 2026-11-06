import type { Session } from './protocol';
import { compareTimestamps } from './time';

/** Server timestamps are fixed-width UTC ISO strings, so lexical order is chronological. */
export function recentActivityOrder(
  a: Pick<Session, 'id' | 'updated_at'>,
  b: Pick<Session, 'id' | 'updated_at'>,
) {
  return compareTimestamps(b.updated_at, a.updated_at) || a.id.localeCompare(b.id);
}

/** Information-panel Agent trees keep creation order while execution progresses. */
export function creationOrder(a: Pick<Session, 'id' | 'created_at'>, b: Pick<Session, 'id' | 'created_at'>) {
  return compareTimestamps(a.created_at, b.created_at) || a.id.localeCompare(b.id);
}

/** Running sessions come first; reading a result never changes its position. */
export function sessionOrder(a: Session, b: Session) {
  const rank = (s: Session) => (s.active_message_id || s.stopping ? 0 : 1);
  return rank(a) - rank(b) || recentActivityOrder(a, b);
}
