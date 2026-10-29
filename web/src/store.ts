import { createSignal } from 'solid-js';
import { agentStatus, agentStatuses } from './agent-status';
import { Projection } from './state';
import { recentActivityOrder } from './session-order';
import { type SessionView } from './session-view';
import type { Project, Models, Session } from './protocol';
import { projectOf, sessionIdOf, sessionOf, targetFrom, targetReady } from './pane-target';
import { isCompacting } from './message-parts';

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
    return [...projectRegistry.values()].filter((p) => !p.archived);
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
  if (previous?.active_message_id !== view.active_message_id && openedSessionId() !== view.id)
    unread.add(view.id);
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
          isCompacting(view.current_step ?? undefined))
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
    .sort(recentActivityOrder)
    .map((s) => ({ id: s.id, title: s.title || '新会话' }));
}
