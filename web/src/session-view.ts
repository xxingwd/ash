import { createWorkspace } from './panels';
import { createStore } from 'solid-js/store';
import { batch, createSignal } from 'solid-js';
import { persistSubmission, readPreference, writePreference } from './preferences';
import type { Input, Project } from './protocol';

type ComposerAttachment =
  { kind: 'image'; media_type: string; data: string } | { kind: 'file'; name: string; text: string };

const fileMarker = '文件：';

function fileAttachment(text: string): Extract<ComposerAttachment, { kind: 'file' }> | undefined {
  if (!text.startsWith(fileMarker)) return;
  const split = text.indexOf('\n');
  if (split <= fileMarker.length) return;
  return { kind: 'file', name: text.slice(fileMarker.length, split), text: text.slice(split + 1) };
}

export function messageInput(message: string, attachments: readonly ComposerAttachment[]): Input {
  const content: Input['content'] = [];
  if (message.trim()) content.push({ kind: 'text', text: message });
  for (const attachment of attachments) {
    if (attachment.kind === 'file')
      content.push({ kind: 'text', text: `${fileMarker}${attachment.name}\n${attachment.text}` });
    else content.push({ kind: 'image', media_type: attachment.media_type, data: attachment.data });
  }
  return { content };
}

/** Inverse of messageInput. A typed message that itself uses the file marker is not distinguished. */
export function composerFromInput(input: Input): { message: string; attachments: ComposerAttachment[] } {
  const texts: string[] = [];
  const attachments: ComposerAttachment[] = [];
  for (const part of input.content) {
    if (part.kind === 'image') attachments.push(part);
    else {
      const file = fileAttachment(part.text);
      if (file) attachments.push(file);
      else texts.push(part.text);
    }
  }
  return { message: texts.join('\n'), attachments };
}

export type BranchAction = 'fork' | 'edit' | 'regenerate' | 'select';
type SessionActionKind = BranchAction | 'cancel' | 'compact';

type CopyRequest = {
  source_session_id: string;
  session_id: string;
};
type BranchRequest = {
  action: BranchAction;
  target: string;
  params: { branch_id: string; [key: string]: string };
};

/** Send and model changes own their tickets; exclusive actions share one slot. */
type InFlight = {
  send: object | null;
  model: object | null;
  action: { kind: SessionActionKind; ticket: object } | null;
};

type CreateRequest = { session_id: string; project_id: string; model: string };
type SessionTarget =
  { kind: 'project' } | { kind: 'creating'; request: CreateRequest } | { kind: 'session'; id: string };

export type SessionView = ReturnType<typeof createSessionView>;
function createSessionView(project: Project, sessionId: string | null) {
  const [target, setTarget] = createSignal<SessionTarget>(
    sessionId === null ? { kind: 'project' } : { kind: 'session', id: sessionId },
  );
  const currentSessionId = () => {
    const current = target();
    return current.kind === 'session' ? current.id : null;
  };
  const [composer, setComposer] = createStore({ message: '', attachments: [] as ComposerAttachment[] });
  return {
    projectId: project.id,
    target,
    setTarget,
    get sessionId() {
      return currentSessionId();
    },
    get key() {
      return `${project.id}/${currentSessionId() ?? ''}`;
    },
    composer,
    setComposer,
    uncertain: null as { id: string; session: string; branch: string; text: string; input: Input } | null,
    pendingCopy: null as CopyRequest | null,
    pendingBranch: null as BranchRequest | null,
    inflight: { send: null, model: null, action: null } as InFlight,
    loaded: false,
    workspace: createWorkspace(currentSessionId, project.directory),
  };
}

/** Each project has one new-session input; visited server sessions own their separate input. */
export const projectViews = new Map<string, SessionView>();
export const sessionViews = new Map<string, SessionView>();

export function pendingCreation(projectId: string): CreateRequest | null {
  try {
    const request = JSON.parse(readPreference(`ash.create.${projectId}`) || 'null');
    return typeof request?.session_id === 'string' &&
      request.project_id === projectId &&
      typeof request.model === 'string'
      ? request
      : null;
  } catch {
    return null;
  }
}

export function visitProject(project: Project) {
  let view = projectViews.get(project.id);
  if (!view) {
    view = createSessionView(project, null);
    restoreInput(view);
    const request = pendingCreation(project.id);
    if (request) view.setTarget({ kind: 'creating', request });
    projectViews.set(project.id, view);
  }
  return view;
}

export function findSessionView(id: string) {
  return (
    sessionViews.get(id) ??
    [...projectViews.values()].find((view) => {
      const target = view.target();
      return target.kind === 'creating' && target.request.session_id === id;
    })
  );
}

export function visitSession(id: string, project: Project) {
  let view = sessionViews.get(id);
  if (!view) {
    view = findSessionView(id);
    if (!view && pendingCreation(project.id)?.session_id === id) view = visitProject(project);
    if (view) completeSession(view, id);
    else {
      view = createSessionView(project, id);
      restoreInput(view);
      sessionViews.set(id, view);
    }
  }
  return view;
}

function inputSnapshot(view: SessionView) {
  const { message: text, attachments } = view.composer;
  return text || attachments.length ? { text, attachments } : null;
}

export function saveInput(view: SessionView) {
  const input = inputSnapshot(view);
  writePreference(`ash.input.${view.key}`, input ? JSON.stringify(input) : null);
}

export function completeSession(view: SessionView, id: string) {
  if (view.sessionId === id) return;
  const projectKey = view.key;
  const input = inputSnapshot(view);
  const sessionKey = `ash.input.${view.projectId}/${id}`;
  if (input) persistSubmission(sessionKey, input);
  else writePreference(sessionKey, null);
  batch(() => {
    view.setTarget({ kind: 'session', id });
    sessionViews.set(id, view);
    projectViews.delete(view.projectId);
    writePreference(`ash.input.${projectKey}`, null);
    for (const legacyKey of [`ash.draft.${view.projectId}`, `ash.draft.${id}`])
      writePreference(legacyKey, null);
    writePreference(`ash.create.${view.projectId}`, null);
  });
}

function restoreInput(view: SessionView) {
  try {
    const currentKey = `ash.input.${view.key}`;
    const legacyKeys = [`ash.draft.${view.sessionId ?? view.projectId}`];
    // A pending creation draft belongs to the project view, not to every session
    // in that project. Otherwise visiting another session can display its input.
    if (view.sessionId === null) {
      const pending = pendingCreation(view.projectId);
      if (pending) legacyKeys.push(`ash.draft.${pending.session_id}`);
    }
    const saved =
      readPreference(currentKey) ?? legacyKeys.map(readPreference).find((value) => value !== null);
    const input = JSON.parse(saved || 'null');
    if (input) {
      view.setComposer({ message: input.text || '', attachments: input.attachments || [] });
      // Do not delete the legacy copy unless the replacement was saved.
      if (readPreference(currentKey) === null) persistSubmission(currentKey, input);
      for (const key of legacyKeys) writePreference(key, null);
    }
  } catch {
    /* Ignore unreadable local input. */
  }
  if (view.sessionId === null) return;
  try {
    view.uncertain = JSON.parse(readPreference(`ash.uncertain.${view.sessionId}`) || 'null');
    view.pendingCopy = JSON.parse(readPreference(`ash.copy.${view.sessionId}`) || 'null');
    view.pendingBranch = JSON.parse(readPreference(`ash.branch.${view.sessionId}`) || 'null');
    if (view.uncertain && !view.composer.message && !view.composer.attachments.length)
      view.setComposer(composerFromInput(view.uncertain.input));
  } catch {
    view.uncertain = null;
    view.pendingCopy = null;
    view.pendingBranch = null;
  }
}

export function beginAction(view: SessionView, kind: SessionActionKind, replace = false) {
  if (view.inflight.action && !replace) return null;
  const ticket = {};
  view.inflight.action = { kind, ticket };
  return ticket;
}

export function endAction(view: SessionView, ticket: object) {
  if (view.inflight.action?.ticket === ticket) view.inflight.action = null;
}
