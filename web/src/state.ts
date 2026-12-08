import type { Branch, Change, Project, Scope, Session } from './protocol';

export type ScopeFacts = {
  scope: Scope;
  projects: Project[];
  sessions: Session[];
  branches: Branch[];
  rowsOnly?: true;
};
import { SessionContent } from './session-content';

function visibleParent(session?: Session): string | null {
  return session && !session.archived ? session.parent_id : null;
}

/** Navigation rows and the address book for shared session content. */
export class SessionDirectory {
  private readonly sessionRows = new Map<string, Session>();
  readonly sessions: ReadonlyMap<string, Session> = this.sessionRows;
  private childrenByParent: ReadonlyMap<string, readonly string[]> | undefined;
  private readonly contents = new Map<string, SessionContent>();
  private readonly deletedSessions = new Set<string>();
  trimmed: (id: string) => void = () => {};

  content(id: string) {
    let content = this.contents.get(id);
    if (!content) {
      content = new SessionContent(
        id,
        () => this.sessions.get(id)?.selected_branch_id,
        (id) => this.trimmed(id),
        (owner) => this.sessions.get(owner)?.selected_branch_id,
      );
      this.contents.set(id, content);
    }
    return content;
  }
  existingContent(id: string) {
    return this.contents.get(id);
  }
  reader() {
    let owner: SessionContent | undefined;
    let handle: ReturnType<SessionContent['reader']> | undefined;
    return {
      use: (id: string, ids: readonly string[]) => {
        const content = this.content(id);
        if (content !== owner) {
          handle?.release();
          owner = content;
          handle = content.reader();
        }
        handle?.use(ids);
      },
      release: () => handle?.release(),
    };
  }
  sessionPresence(id: string): 'present' | 'deleted' | 'unknown' {
    return this.sessions.has(id) ? 'present' : this.deletedSessions.has(id) ? 'deleted' : 'unknown';
  }
  sessionChildrenIndex(): ReadonlyMap<string, readonly string[]> {
    if (this.childrenByParent) return this.childrenByParent;
    const index = new Map<string, string[]>();
    for (const session of this.sessions.values()) {
      const parent = visibleParent(session);
      if (!parent) continue;
      const siblings = index.get(parent);
      if (siblings) siblings.push(session.id);
      else index.set(parent, [session.id]);
    }
    return (this.childrenByParent = index);
  }
  putSession(session: Session) {
    if (this.deletedSessions.has(session.id)) return;
    const previous = this.sessions.get(session.id);
    if (previous && BigInt(previous.revision) > BigInt(session.revision)) return;
    if (visibleParent(previous) !== visibleParent(session)) this.childrenByParent = undefined;
    this.sessionRows.set(session.id, session);
    if (previous?.selected_branch_id !== session.selected_branch_id)
      this.contents.get(session.id)?.branchChanged();
  }
  resetDetails(dispose: boolean) {
    for (const { details } of this.contents.values()) {
      if (dispose) details.clear();
      else details.disconnect();
    }
  }
  resetInstance() {
    this.childrenByParent = undefined;
    this.sessionRows.clear();
    this.deletedSessions.clear();
    for (const content of this.contents.values()) content.reset();
  }
  private dropSession(id: string) {
    this.deletedSessions.add(id);
    if (visibleParent(this.sessions.get(id))) this.childrenByParent = undefined;
    this.sessionRows.delete(id);
    this.contents.get(id)?.reset();
    this.contents.delete(id);
    for (const content of this.contents.values()) content.dropProcessOwner(id);
  }
  installMetadata(metadata: ScopeFacts) {
    const scope = metadata.scope;
    const owner =
      scope.kind === 'session' ? metadata.sessions.find((s) => s.id === scope.session_id) : undefined;
    const current = owner && this.sessions.get(owner.id);
    const acceptBranches =
      !metadata.rowsOnly && !!owner && (!current || BigInt(owner.revision) >= BigInt(current.revision));
    for (const session of metadata.sessions) this.putSession(session);
    if (scope.kind === 'session' && acceptBranches && this.sessionPresence(scope.session_id) !== 'deleted') {
      const content = this.content(scope.session_id);
      content.branches.clear();
      for (const branch of metadata.branches) content.branches.set(branch.id, branch);
    }
  }
  apply(change: Change) {
    switch (change.kind) {
      case 'session_deleted':
        this.dropSession(change.session_id);
        break;
      case 'items_removed':
        this.content(change.session_id);
        for (const content of this.contents.values())
          if (
            content.id === change.session_id ||
            content.turns.get(change.turn_id)?.session_id === change.session_id
          )
            content.itemsRemoved(change.turn_id, change.item_ids);
        break;
      case 'timeline_changed':
        this.content(change.session_id);
        for (const content of this.contents.values())
          if (
            content.id === change.session_id ||
            content.turns.get(change.turn_id)?.session_id === change.session_id
          )
            content.invalidateTimeline(change.turn_id);
        break;
    }
  }
  releaseObservation(id: string, retain: boolean) {
    const owner = this.contents.get(id);
    if (retain) owner?.pauseObservation();
    else owner?.releaseObservation();
    owner?.trim();
  }
}

export const facts = new SessionDirectory();
