import type { Project, Session } from './protocol';
import { sessionMutations, type SessionView } from './session-view';
import { rpc } from './rpc';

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

/** A branch write owns the draft and sends its captured revision, regardless of observers. */
export function branchReady(view: SessionView | null, session: Session | null | undefined) {
  rpc.identity();
  return (
    !!view &&
    !!session &&
    view.sessionId === session.id &&
    !view.disposed &&
    rpc.connected &&
    !session.stopping &&
    !sessionMutations.has(session.id) &&
    !view.inflight.action &&
    !view.inflight.send &&
    !view.inflight.model
  );
}

export function compactReady(view: SessionView | null, session: Session | null | undefined) {
  rpc.identity();
  return (
    !!view &&
    !!session &&
    view.sessionId === session.id &&
    !view.disposed &&
    rpc.connected &&
    !session.stopping &&
    !session.active_turn_id &&
    !session.queued &&
    !view.pendingBranch &&
    !sessionMutations.has(session.id) &&
    !view.inflight.action &&
    !view.inflight.send
  );
}

export function modelReady(view: SessionView | null, session: Session | null | undefined) {
  if (!view || view.disposed || view.inflight.model || view.inflight.send) return false;
  if (view.target().kind === 'project') return true;
  rpc.identity();
  return (
    !!session &&
    view.sessionId === session.id &&
    rpc.connected &&
    !session.stopping &&
    !session.active_turn_id &&
    !session.queued &&
    !view.inflight.action &&
    !view.pendingBranch &&
    !sessionMutations.has(session.id)
  );
}

/** Sending needs an exact selected target, not a completed transcript observation. */
export function sendReady(
  view: SessionView | null,
  session: Session | null | undefined,
  ticket: object | null = null,
): boolean {
  rpc.identity();
  if (
    !view ||
    view.disposed ||
    !rpc.connected ||
    view.pendingBranch ||
    view.inflight.send !== ticket ||
    view.inflight.model ||
    view.inflight.action
  )
    return false;
  const target = view.target();
  if (
    target.kind !== 'project' &&
    sessionMutations.has(target.kind === 'session' ? target.id : target.request.session_id)
  )
    return false;
  if (view.sessionId === null) return true;
  if (!session || session.id !== view.sessionId || !session.selected_branch_id || session.stopping)
    return false;
  const pending = view.uncertain;
  return !pending || (pending.session === session.id && pending.branch === session.selected_branch_id);
}

/** Stop operates on an exact Turn, independently of send and transcript readiness. */
export function cancellableTurn(view: SessionView, session: Session | null | undefined) {
  rpc.identity();
  return rpc.connected &&
    !view.disposed &&
    session &&
    session.id === view.sessionId &&
    !session.stopping &&
    view.inflight.action?.kind !== 'cancel'
    ? session.active_turn_id
    : null;
}
