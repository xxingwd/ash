import type { Project, Session } from './protocol';
import type { SessionView } from './session-view';
import { rpc } from './rpc';
import { subscriptions } from './subscriptions';

export type PaneId = 'primary' | 'preview';

/** One pane target. Project, live session, and empty are mutually exclusive. */
export type PaneTarget =
  | { kind: 'empty' }
  | { kind: 'project'; view: SessionView; project: Project | null }
  | { kind: 'session'; view: SessionView; project: Project | null; session: Session | null };

export function targetFrom(
  view: SessionView | null,
  project: Project | null,
  session: Session | null,
): PaneTarget {
  if (!view) return { kind: 'empty' };
  if (view.sessionId === null) return { kind: 'project', view, project };
  return { kind: 'session', view, project, session };
}

export function viewOf(target: PaneTarget): SessionView | null {
  return target.kind === 'empty' ? null : target.view;
}

export function projectOf(target: PaneTarget): Project | null {
  return target.kind === 'empty' ? null : target.project;
}

export function sessionOf(target: PaneTarget): Session | null {
  return target.kind === 'session' ? target.session : null;
}

export function sessionIdOf(target: PaneTarget): string | null {
  return target.kind === 'session' ? target.view.sessionId : null;
}

export function directoryOf(target: PaneTarget): string | undefined {
  return projectOf(target)?.directory;
}

/** New-session inputs can send before their session scope exists. Live sessions cannot. */
export function viewReady(view: SessionView | null): boolean {
  if (!view || !rpc.connected) return false;
  return view.sessionId === null || subscriptions.isReady({ kind: 'session', session_id: view.sessionId });
}

/** Stop operates on an exact Turn, independently of send and transcript readiness. */
export function cancellableTurn(view: SessionView, session: Session | null | undefined) {
  return rpc.connected && !view.disposed && !session?.stopping && view.inflight.action?.kind !== 'cancel'
    ? (session?.active_turn_id ?? null)
    : null;
}

export function targetReady(target: PaneTarget): boolean {
  return viewReady(viewOf(target));
}
