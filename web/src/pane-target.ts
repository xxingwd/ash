import type { Project, Session } from './protocol';
import type { SessionView } from './session-view';
import { rpc } from './rpc';
import { subscriptions } from './subscriptions';

export type PaneId = 'primary' | 'preview';

/** One pane target. Draft, live session, and empty are mutually exclusive. */
export type PaneTarget =
  | { kind: 'empty' }
  | { kind: 'draft'; view: SessionView; project: Project | null }
  | { kind: 'session'; view: SessionView; project: Project | null; session: Session | null };

export function targetFrom(
  view: SessionView | null,
  project: Project | null,
  session: Session | null,
): PaneTarget {
  if (!view) return { kind: 'empty' };
  if (view.draft) return { kind: 'draft', view, project };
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
  return target.kind === 'session' ? target.view.id : null;
}

export function directoryOf(target: PaneTarget): string | undefined {
  return projectOf(target)?.directory;
}

/** Drafts can send before their session scope exists. Live sessions cannot. */
export function viewReady(view: SessionView | null): boolean {
  if (!view || !rpc.connected) return false;
  return view.draft || subscriptions.isReady({ kind: 'session', session_id: view.id });
}

export function targetReady(target: PaneTarget): boolean {
  return viewReady(viewOf(target));
}
