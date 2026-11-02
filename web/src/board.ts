import type { Session } from './protocol';
import type { BoardFilters } from './pane-state';
import { agentStatus } from './agent-status';
import { sessionOrder } from './session-order';
import { displayToolName } from './tool-display';

function searchableText(session: Session) {
  const body = session.current_step?.body;
  const step =
    body?.kind === 'tool'
      ? `${body.name}\n${displayToolName(body.name)}`
      : body?.kind === 'image'
        ? body.alt
        : body?.kind === 'text' || body?.kind === 'reasoning'
          ? body.text
          : '';
  return [session.title, session.name, step].filter(Boolean).join('\n').toLowerCase();
}

function matches(session: Session, filters: BoardFilters, query: string) {
  return (
    (filters.showChildren || !session.parent_id) &&
    (!filters.projectId || session.project_id === filters.projectId) &&
    (filters.status === 'all' || agentStatus(session) === filters.status) &&
    (!query || searchableText(session).includes(query))
  );
}

/** Stable IDs preserve cards while priority or activity changes. */
export function filterAgents(
  sessions: readonly Session[],
  filters: BoardFilters,
  unread: ReadonlySet<string> = new Set(),
): string[] {
  const query = filters.query.trim().toLowerCase();
  return sessions
    .filter((session) => !session.archived && matches(session, filters, query))
    .sort((a, b) => sessionOrder(a, b, unread))
    .map((session) => session.id);
}
