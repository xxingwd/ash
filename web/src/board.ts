import type { Session } from './protocol';
import type { BoardFilters } from './pane-state';
import { agentStatus } from './agent-status';
import { creationOrder } from './session-order';
import { displayToolName } from './tool-display';
import { contextText } from './context';

function searchableText(session: Session) {
  const body = session.current_step?.body;
  const step =
    body?.kind === 'tool'
      ? `${body.name}\n${displayToolName(body.name)}`
      : body?.kind === 'image'
        ? body.alt
        : body?.kind === 'summary'
          ? body.progress.kind === 'finished'
            ? body.progress.text
            : ''
          : body?.kind === 'context'
            ? contextText(body.update)
            : body?.text;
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

/** Flat, stable IDs keep cards in creation order across execution updates. */
export function filterAgents(sessions: readonly Session[], filters: BoardFilters): string[] {
  const query = filters.query.trim().toLowerCase();
  return sessions
    .filter((session) => !session.archived && matches(session, filters, query))
    .sort(creationOrder)
    .map((session) => session.id);
}
