import { createSignal } from 'solid-js';
import { agentStatus, agentStatuses, type SessionActivity } from './agent-status';
import { facts } from './state';
export { facts } from './state';
import { sessionOrder } from './session-order';
import { hasNewResult } from './session-completion';
import { projectViews, findSessionView, sessionMutations, type SessionView } from './session-view';
import type { Project, Models, Session } from './protocol';
import type { PaneId } from './pane-target';
import { projectOf, sessionIdOf, sessionOf, targetFrom } from './pane-target';

/** Board preview can show the shared project draft, a session, or an explicit empty state. */
export type BoardPreview =
  | { kind: 'closed' }
  | { kind: 'project'; id: string }
  | { kind: 'session'; id: string }
  | { kind: 'missing'; id: string; project?: boolean; failed?: boolean };

type Surface =
  | { kind: 'session'; route?: SessionRouteStatus }
  | { kind: 'board'; preview: BoardPreview }
  | { kind: 'bots'; rootId?: string };

function channel() {
  const [version, set] = createSignal(0);
  return { version, publish: () => set((v) => v + 1) };
}
export const header = channel(),
  projects = channel(),
  archives = channel(),
  conversation = channel(),
  queue = channel(),
  agents = channel();
// Bot session roots have their own SessionIds but share the owning Bot's workspace.
export const externalBotOwners = new Map<string, string>();

export function isExternalBotSession(id: string | null | undefined) {
  return !!id && externalBotOwners.has(facts.sessions.get(id)?.root_id ?? id);
}

export const projectRegistry = new Map<string, Project>();
export const [projectOrderBusy, setProjectOrderBusy] = createSignal(false);

/** Only reorder identities: keep concurrent metadata updates and append newly received projects. */
export function orderProjects(ids: readonly string[]) {
  const remaining = new Map(projectRegistry);
  projectRegistry.clear();
  for (const id of ids) {
    const project = remaining.get(id);
    if (project) {
      projectRegistry.set(id, project);
      remaining.delete(id);
    }
  }
  for (const [id, project] of remaining) projectRegistry.set(id, project);
}

export type SessionRouteStatus = { kind: 'loading' | 'missing' | 'error'; id: string };

export const ui = {
  get projects() {
    return [...projectRegistry.values()].filter((p) => !p.archived);
  },
  /** Formally opened session. Independent of board preview. */
  opened: null as SessionView | null,
  surface: { kind: 'session' } as Surface,
  models: null as Models | null,
};

function openedTarget() {
  const view = ui.opened;
  return targetFrom(
    view,
    view ? (projectRegistry.get(view.projectId) ?? view.project) : null,
    view && view.sessionId !== null ? (facts.sessions.get(view.sessionId) ?? null) : null,
  );
}

export function openedSessionId() {
  return sessionIdOf(openedTarget());
}

export function openedSession() {
  return sessionOf(openedTarget());
}

export function openedProject() {
  return projectOf(openedTarget());
}

export function boardPreview(): BoardPreview {
  return ui.surface.kind === 'board' ? ui.surface.preview : { kind: 'closed' };
}

export function previewSessionId() {
  const preview = boardPreview();
  return preview.kind === 'session' || preview.kind === 'missing' ? preview.id : null;
}

/** Both layouts resolve the same cached view, including each project's unsent draft. */
export function previewView(): SessionView | null {
  const preview = boardPreview();
  if (preview.kind === 'project') return projectViews.get(preview.id) ?? null;
  if (preview.kind === 'session') return findSessionView(preview.id) ?? null;
  return null;
}

/** A live board preview or the formal session. Missing previews are not watched. */
export function sessionWatched(id: string) {
  if (openedSessionId() === id) return true;
  const preview = boardPreview();
  return preview.kind === 'session' && preview.id === id;
}

/** Whether this pane still shows the session captured when a request started. */
export function paneShows(paneId: PaneId, view: SessionView) {
  if (paneId === 'preview') return previewView() === view;
  return ui.opened === view;
}

export function directoryMutationBlocked(id: string): boolean {
  const view = findSessionView(id);
  return sessionMutations.has(id) || !!(view?.inflight.action || view?.inflight.send || view?.inflight.model);
}

export const unread = new Set<string>();
export function observeView(view: Session) {
  const previous = facts.sessions.get(view.id);
  if (hasNewResult(previous, view) && !sessionVisible(view.id)) unread.add(view.id);
}

function sessionVisible(id: string) {
  if (typeof document === 'undefined' || document.hidden || !document.hasFocus()) return false;
  return [...document.querySelectorAll<HTMLElement>('.conversation-pane')].some(
    (node) =>
      node.dataset.session === id &&
      node.dataset.ready === 'true' &&
      !!node.getClientRects().length &&
      !node.closest('[hidden]') &&
      getComputedStyle(node).visibility === 'visible',
  );
}

export function markSessionRead(id: string) {
  if (sessionVisible(id) && unread.delete(id)) projects.publish();
}

export function visibleSessionIds(
  ids: readonly string[],
  limit: number,
  selected: string | null,
  scope?: HTMLElement,
) {
  const rows = ids.slice(0, limit);
  const active = typeof document === 'undefined' ? null : document.activeElement;
  const focused =
    !scope || (active && scope.contains(active))
      ? active?.closest<HTMLElement>('[data-session]')?.dataset.session
      : undefined;
  for (const id of [selected, focused]) if (id && ids.includes(id) && !rows.includes(id)) rows.push(id);
  return rows;
}

export function recentSessions() {
  return [...facts.sessions.values()]
    .filter(
      (s) =>
        !s.parent_id &&
        !s.archived &&
        projectRegistry.has(s.project_id) &&
        !projectRegistry.get(s.project_id)!.archived,
    )
    .sort(sessionOrder);
}

const noChildren: readonly string[] = [];

export function sessionChildren(id: string): readonly string[] {
  agents.version();
  return facts.sessionChildrenIndex().get(id) ?? noChildren;
}

export type DescendantCounts = { total: number; running: number };

/** Compute each subtree once, including descendants that are filtered out of the board. */
export function sessionDescendantCounts(): ReadonlyMap<string, DescendantCounts> {
  agents.version();
  const children = facts.sessionChildrenIndex();
  const counts = new Map<string, DescendantCounts>();
  for (const parent of children.keys()) {
    if (counts.has(parent)) continue;
    // Visit each uncounted subtree bottom-up without recursion on the session depth.
    const pending = [parent];
    for (let i = 0; i < pending.length; i++)
      for (const child of children.get(pending[i])!)
        if (children.has(child) && !counts.has(child)) pending.push(child);
    while (pending.length) {
      const id = pending.pop()!;
      const members = children.get(id)!;
      let total = members.length;
      let running = 0;
      for (const child of members) {
        if (isRunning(facts.sessions.get(child))) running++;
        const descendants = counts.get(child);
        if (descendants) {
          total += descendants.total;
          running += descendants.running;
        }
      }
      counts.set(id, { total, running });
    }
  }
  return counts;
}

export function sessionCounts(sessions: readonly Session[]) {
  return {
    unread: sessions.filter((s) => unread.has(s.id)).length,
    running: sessions.filter((s) => isRunning(s)).length,
  };
}

export function projectName(project: { directory: string; name?: string | null }) {
  return project.name || project.directory.split(/[\\/]/).filter(Boolean).at(-1) || project.directory;
}
export function isRunning(view?: Pick<SessionActivity, 'active_turn_id' | 'stopping'>) {
  return !!view?.active_turn_id || !!view?.stopping;
}
export function phaseLabel(view?: (SessionActivity & { id: string }) | null) {
  const state = view?.active_turn_id
    ? facts.existingContent(view.id)?.turns.get(view.active_turn_id)?.state
    : undefined;
  return view?.stopping
    ? '正在停止'
    : view?.active_turn_id &&
        ((state?.kind === 'running' && state.execution === 'compaction') ||
          (view.current_step?.body.kind === 'summary' && view.current_step.body.phase === 'running'))
      ? '正在压缩'
      : agentStatuses[agentStatus(view)];
}
export function outcomeLabel(view?: Session | null) {
  if (!view || isRunning(view)) return null;
  switch (view.last_result?.kind) {
    case 'failed':
      return '上轮失败';
    case 'cancelled':
      return '上轮已取消';
    case 'interrupted':
      return '上轮中断';
    case 'truncated':
      return '上轮截断';
    case 'stopped':
      return view.last_result.reason === 'max_tokens' ? '上轮达到上限' : '上轮成功';
    case 'yielded':
      return '上轮已让出';
    case undefined:
      return null;
  }
}
export function statusLine(view?: Session | null) {
  const phase = phaseLabel(view);
  const outcome = outcomeLabel(view);
  return outcome ? `${phase} · ${outcome}` : phase;
}
const rootSession = (session: Session) => !session.parent_id && !session.archived;
const sessionSummary = (session: Session) => ({ id: session.id, title: session.title || '新会话' });

export function sessionsFor(project: Project) {
  return [...facts.sessions.values()]
    .filter((session) => session.project_id === project.id && rootSession(session))
    .sort(sessionOrder)
    .map(sessionSummary);
}

/** Build project lists in one pass; callers control when the projection is refreshed. */
export function sessionsByProject() {
  const groups = new Map<string, Session[]>();
  for (const session of facts.sessions.values()) {
    if (!rootSession(session)) continue;
    let group = groups.get(session.project_id);
    if (!group) groups.set(session.project_id, (group = []));
    group.push(session);
  }
  return new Map(
    [...groups].map(([id, group]) => [id, group.sort(sessionOrder).map(sessionSummary)] as const),
  );
}
