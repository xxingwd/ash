import { createSignal } from 'solid-js';
import { agentStatus, agentStatuses } from './agent-status';
import { Projection } from './state';
import { sessionOrder } from './session-order';
import { type SessionView } from './session-view';
import type { Project, Models, Session } from './protocol';
import { projectOf, sessionIdOf, sessionOf, targetFrom, targetReady } from './pane-target';

/** Board preview is closed, open, or explicitly missing. These cannot be combined. */
export type BoardPreview =
  { kind: 'closed' } | { kind: 'session'; id: string } | { kind: 'missing'; id: string };

export type Surface = { kind: 'session' } | { kind: 'board'; preview: BoardPreview };

/** Sidebar archive, delete, and copy. Not a flag on whichever session happens to be open. */
export type NavigationBusy =
  | null
  | { kind: 'copy'; sourceId: string; ticket: object }
  | { kind: 'archive'; sessionId: string; ticket: object }
  | { kind: 'delete'; sessionId: string; ticket: object };

function channel() {
  const [version, set] = createSignal(0);
  return { version, publish: () => set((v) => v + 1) };
}
export const header = channel(),
  projects = channel(),
  conversation = channel(),
  agents = channel(),
  messages = channel();
export const facts = new Projection();
export const projectRegistry = new Map<string, Project>();

export const ui = {
  get projects() {
    const activity = new Map<string, string>();
    for (const session of facts.sessions.values()) {
      if (!session.archived && session.updated_at > (activity.get(session.project_id) ?? ''))
        activity.set(session.project_id, session.updated_at);
    }
    return [...projectRegistry.values()]
      .filter((p) => !p.archived)
      .sort(
        (a, b) =>
          (activity.get(b.id) ?? '').localeCompare(activity.get(a.id) ?? '') ||
          a.directory.localeCompare(b.directory),
      );
  },
  /** Formally opened session. Independent of board preview. */
  opened: null as SessionView | null,
  surface: { kind: 'session' } as Surface,
  busy: null as NavigationBusy,
  models: null as Models | null,
};

export function openedTarget() {
  const view = ui.opened;
  return targetFrom(
    view,
    view ? (projectRegistry.get(view.projectId) ?? null) : null,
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

export function openedReady() {
  return targetReady(openedTarget());
}

export function boardPreview(): BoardPreview {
  return ui.surface.kind === 'board' ? ui.surface.preview : { kind: 'closed' };
}

export function previewSessionId() {
  const preview = boardPreview();
  return preview.kind === 'closed' ? null : preview.id;
}

/** A live board preview or the formal session. Missing previews are not watched. */
export function sessionWatched(id: string) {
  if (openedSessionId() === id) return true;
  const preview = boardPreview();
  return preview.kind === 'session' && preview.id === id;
}

/** Whether this pane still shows the session captured when a request started. */
export function paneShows(paneId: string, view: SessionView) {
  if (paneId === 'preview') {
    const preview = boardPreview();
    return preview.kind === 'session' && preview.id === view.sessionId;
  }
  return ui.opened === view;
}

/**
 * Navigation ops block the formal session and menus. Another session's pane is unaffected.
 * A session mutation blocks only that session view, which both panes share.
 */
export function interactionLocked(view: SessionView | null = ui.opened) {
  if (ui.busy && (view == null || view === ui.opened)) return true;
  return !!(view?.inflight.action || view?.inflight.send || view?.inflight.model);
}

export const unread = new Set<string>();
export function observeView(view: Session) {
  const previous = facts.sessions.get(view.id);
  if (
    previous?.active_message_id &&
    !view.active_message_id &&
    view.last_result &&
    previous.selected_branch_id === view.selected_branch_id &&
    previous.current_step?.body.kind !== 'summary' &&
    !sessionVisible(view.id)
  )
    unread.add(view.id);
}

export function sessionVisible(id: string) {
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

export const compareSessions = (a: Session, b: Session) => sessionOrder(a, b, unread);

export function visibleSessionIds(ids: readonly string[], limit: number, selected: string | null) {
  const rows = ids.slice(0, limit);
  const focused =
    typeof document === 'undefined'
      ? undefined
      : document.activeElement?.closest<HTMLElement>('[data-session]')?.dataset.session;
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
    .sort(compareSessions);
}

export function sessionFamily(id: string): Session[] {
  const children = new Map<string, Session[]>();
  for (const session of facts.sessions.values()) {
    if (!session.archived && session.parent_id) {
      const siblings = children.get(session.parent_id) ?? [];
      siblings.push(session);
      children.set(session.parent_id, siblings);
    }
  }
  const visit = (key: string): Session[] => (children.get(key) ?? []).flatMap((s) => [s, ...visit(s.id)]);
  return visit(id);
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
export function isRunning(view?: Session) {
  return !!view?.active_message_id || !!view?.stopping;
}
export function phaseLabel(view?: Session | null) {
  return view?.stopping
    ? '正在停止'
    : view?.active_message_id &&
        (facts.messages.get(view.active_message_id)?.kind === 'compaction' ||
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
export function sessionsFor(project: Project) {
  return [...facts.sessions.values()]
    .filter((s) => s.project_id === project.id && !s.parent_id && !s.archived)
    .sort(compareSessions)
    .map((s) => ({ id: s.id, title: s.title || '新会话' }));
}
