import type { Session } from './protocol';
import type { BoardFilters } from './pane-state';
import { agentStatus } from './agent-status';

/** Stable session IDs preserve group and card DOM identity across fact updates. */
export type AgentGroup = {
  rootId: string;
  sessionIds: string[];
};

function searchableText(session: Session) {
  const body = session.current_step?.body;
  const step = body?.kind === 'tool' ? body.name : body?.kind === 'image' ? body.alt : body?.text;
  return [session.title, session.name, step].filter(Boolean).join('\n').toLowerCase();
}

function matches(session: Session, filters: BoardFilters, query: string) {
  return (
    (!filters.projectId || session.project_id === filters.projectId) &&
    (filters.status === 'all' || agentStatus(session) === filters.status) &&
    (!query || searchableText(session).includes(query))
  );
}

function creationOrder(a: Session, b: Session) {
  return a.created_at.localeCompare(b.created_at) || a.id.localeCompare(b.id);
}

/** Matching children retain their root for context; execution never changes ordering. */
export function groupAgents(sessions: readonly Session[], filters: BoardFilters): AgentGroup[] {
  const visible = sessions.filter((session) => !session.archived).sort(creationOrder);
  const query = filters.query.trim().toLowerCase();
  const membersByRoot = new Map<string, string[]>();
  for (const session of visible.filter((session) => matches(session, filters, query))) {
    const members = membersByRoot.get(session.root_id) ?? [];
    members.push(session.id);
    membersByRoot.set(session.root_id, members);
  }
  return visible.flatMap((root) => {
    const members = membersByRoot.get(root.id);
    if (root.parent_id || !members || (filters.projectId && root.project_id !== filters.projectId)) return [];
    return [{ rootId: root.id, sessionIds: [root.id, ...members.filter((id) => id !== root.id)] }];
  });
}
