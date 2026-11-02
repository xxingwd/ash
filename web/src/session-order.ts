import type { Session } from './protocol';
import { compareTimestamps } from './time';

/** Server timestamps are fixed-width UTC ISO strings, so lexical order is chronological. */
export function recentActivityOrder(
  a: Pick<Session, 'id' | 'updated_at'>,
  b: Pick<Session, 'id' | 'updated_at'>,
) {
  return compareTimestamps(b.updated_at, a.updated_at) || a.id.localeCompare(b.id);
}

/** Agent trees and the board keep their positions while execution progresses. */
export function creationOrder(a: Pick<Session, 'id' | 'created_at'>, b: Pick<Session, 'id' | 'created_at'>) {
  return compareTimestamps(a.created_at, b.created_at) || a.id.localeCompare(b.id);
}

/** Priority is independent of activity; steps and statistics never affect this order. */
export function sessionOrder(a: Session, b: Session, unread: ReadonlySet<string>) {
  const rank = (s: Session) => (unread.has(s.id) ? 0 : s.active_message_id || s.stopping ? 1 : 2);
  return rank(a) - rank(b) || recentActivityOrder(a, b);
}
