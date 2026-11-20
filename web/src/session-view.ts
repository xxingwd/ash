import { createWorkspace } from './panels';
import { createStore } from 'solid-js/store';
import { batch, createSignal } from 'solid-js';
import type { Input, Project } from './protocol';
import {
  commitRecovery,
  readRecovery,
  recoveryChange,
  writeRecovery,
  type BranchAction,
  type BranchRequest,
  type Submission,
  type CreateRequest,
  type DraftInput,
  type RecoveryRecord,
  type RecoveryValues,
} from './recovery';

import { composerFromInput, messageInput, type ComposerAttachment } from './composer-input';
export { messageInput, composerFromInput, type ComposerAttachment } from './composer-input';
export type { BranchAction } from './recovery';

type SessionActionKind = BranchAction | 'cancel' | 'compact';
type OperationKind = 'create' | 'uncertain' | 'copy' | 'branch';
type ViewRecovery = {
  input: RecoveryRecord<'input'>;
  create: RecoveryRecord<'create'>;
  uncertain: RecoveryRecord<'uncertain'> | null;
  copy: RecoveryRecord<'copy'> | null;
  branch: RecoveryRecord<'branch'> | null;
};

/** Send and model changes own their tickets; exclusive actions share one slot. */
type InFlight = {
  send: object | null;
  model: object | null;
  action: { kind: SessionActionKind; ticket: object } | null;
};

type SessionTarget =
  | { kind: 'project' }
  | { kind: 'creating'; request: CreateRequest }
  | { kind: 'session'; id: string };

export type SessionView = ReturnType<typeof createSessionView>;
function createSessionView(project: Project, sessionId: string | null, recovery: ViewRecovery) {
  const request = recovery.create.value;
  const [target, setTarget] = createSignal<SessionTarget>(
    sessionId !== null
      ? { kind: 'session', id: sessionId }
      : request
        ? { kind: 'creating', request }
        : { kind: 'project' },
  );
  const currentSessionId = () => {
    const current = target();
    return current.kind === 'session' ? current.id : null;
  };
  const saved = recovery.input.value;
  const uncertain = recovery.uncertain?.value ?? null;
  const initial = saved
    ? { message: saved.text, attachments: saved.attachments }
    : uncertain
      ? composerFromInput(uncertain.input)
      : { message: '', attachments: [] as ComposerAttachment[] };
  const [composer, setComposer] = createStore(initial);
  return {
    project,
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
    draftModel: sessionId === null ? (saved?.model ?? null) : null,
    uncertain,
    pendingCopy: recovery.copy?.value ?? null,
    pendingBranch: recovery.branch?.value ?? null,
    recovery,
    saving: Promise.resolve(),
    disposed: false,
    inflight: { send: null, model: null, action: null } as InFlight,
    loaded: false,
    workspace: createWorkspace(currentSessionId, project.directory),
  };
}

/** Each project has one new-session input; visited server sessions own their separate input. */
export const projectViews = new Map<string, SessionView>();
export const sessionViews = new Map<string, SessionView>();
const preparingProjects = new Map<string, Promise<SessionView>>();
const preparingSessions = new Map<string, Promise<SessionView>>();
const deletedSessions = new Set<string>();
const forgettingSessions = new Map<string, Promise<void>>();

export async function pendingCreation(projectId: string): Promise<CreateRequest | null> {
  return (await readRecovery('create', projectId)).value;
}

async function loadView(project: Project, sessionId: string | null) {
  const [input, create, uncertain, copy, branch] = await Promise.all([
    readRecovery('input', `${project.id}/${sessionId ?? ''}`),
    readRecovery('create', project.id),
    sessionId ? readRecovery('uncertain', sessionId) : null,
    sessionId ? readRecovery('copy', sessionId) : null,
    sessionId ? readRecovery('branch', sessionId) : null,
  ]);
  return createSessionView(project, sessionId, { input, create, uncertain, copy, branch });
}

function prepareOnce(
  pending: Map<string, Promise<SessionView>>,
  key: string,
  prepare: () => Promise<SessionView>,
) {
  const existing = pending.get(key);
  if (existing) return existing;
  const promise = prepare();
  pending.set(key, promise);
  const finished = () => {
    if (pending.get(key) === promise) pending.delete(key);
  };
  void promise.then(finished, finished);
  return promise;
}

export async function visitProject(project: Project): Promise<SessionView> {
  const existing = projectViews.get(project.id);
  if (existing) return existing;
  return prepareOnce(preparingProjects, project.id, async () => {
    const view = await loadView(project, null);
    const current = view.target();
    if (current.kind === 'creating' && deletedSessions.has(current.request.session_id))
      throw new Error('会话已删除，不能恢复原创建操作。');
    projectViews.set(project.id, view);
    return view;
  });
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

export async function visitSession(id: string, project: Project): Promise<SessionView> {
  if (deletedSessions.has(id)) throw new Error('会话已删除。');
  const existing = sessionViews.get(id);
  if (existing) return existing;
  return prepareOnce(preparingSessions, id, async () => {
    let view = findSessionView(id);
    if (!view && (await pendingCreation(project.id))?.session_id === id) view = await visitProject(project);
    if (view) await completeSession(view, id);
    else view = await loadView(project, id);
    if (deletedSessions.has(id) || view.disposed) throw new Error('会话已删除。');
    sessionViews.set(id, view);
    return view;
  });
}

function inputSnapshot(view: SessionView): DraftInput | null {
  const { message: text, attachments } = view.composer;
  const model = view.sessionId === null ? view.draftModel : null;
  return text || attachments.length || model
    ? { text, attachments: attachments.map((attachment) => ({ ...attachment })), ...(model ? { model } : {}) }
    : null;
}

function serializeView(view: SessionView, operation: () => Promise<void>) {
  const next = view.saving.then(operation);
  // Only keep the queue usable; the original promise still reports failure to its caller.
  view.saving = next.catch(() => {});
  return next;
}

export function saveInput(view: SessionView) {
  return serializeView(view, async () => {
    // Read at execution time: a queued autosave must not resurrect a draft just acknowledged above it.
    if (!view.disposed) await writeRecovery(view.recovery.input, inputSnapshot(view));
  });
}

function operationRecord<K extends OperationKind>(view: SessionView, kind: K): RecoveryRecord<K> {
  const record = view.recovery[kind];
  if (!record) throw new Error('会话恢复记录尚未准备完成。');
  return record as RecoveryRecord<K>;
}

export async function saveOperation<K extends OperationKind>(
  view: SessionView,
  kind: K,
  value: RecoveryValues[K],
) {
  await serializeView(view, async () => {
    if (view.disposed) throw new Error('会话已删除，不能提交操作。');
    await writeRecovery(operationRecord(view, kind), value);
  });
  if (view.disposed) throw new Error('会话已删除，不能提交操作。');
  return operationRecord(view, kind).value as RecoveryValues[K];
}

export function clearOperation<K extends OperationKind>(
  view: SessionView,
  kind: K,
  expected: RecoveryValues[K],
) {
  return serializeView(view, async () => {
    if (view.disposed) return;
    const record = operationRecord(view, kind);
    if (record.value === expected) await writeRecovery(record, null);
  });
}

function sameDraft(a: DraftInput | null, b: DraftInput | null) {
  if (!a || !b) return a === b;
  return (
    a.text === b.text &&
    a.model === b.model &&
    a.attachments.length === b.attachments.length &&
    a.attachments.every((part, index) => {
      const other = b.attachments[index];
      return part.kind === 'image'
        ? other.kind === 'image' && part.media_type === other.media_type && part.data === other.data
        : other.kind === 'file' && part.name === other.name && part.text === other.text;
    })
  );
}

function matchesSubmission(draft: DraftInput | null, pending: Submission) {
  if (!draft || draft.text !== pending.text) return false;
  const current = messageInput(draft.text, draft.attachments);
  return (
    current.content.length === pending.input.content.length &&
    current.content.every((part, index) => {
      const saved = pending.input.content[index];
      return part.kind === 'text'
        ? saved.kind === 'text' && part.text === saved.text
        : saved.kind === 'image' && part.media_type === saved.media_type && part.data === saved.data;
    })
  );
}

/** The operation identity and the draft it clears must survive or disappear together. */
export function finishSubmission(view: SessionView, pending: Submission) {
  return serializeView(view, async () => {
    if (view.disposed || view.uncertain !== pending) return;
    const input = inputSnapshot(view);
    const unchanged = matchesSubmission(input, pending);
    await commitRecovery([
      recoveryChange(operationRecord(view, 'uncertain'), null),
      recoveryChange(view.recovery.input, unchanged ? null : input),
    ]);
    if (view.disposed || view.uncertain !== pending) return;
    view.uncertain = null;
    if (unchanged && sameDraft(inputSnapshot(view), input))
      view.setComposer({ message: '', attachments: [] });
  });
}

function mergeDraft(current: DraftInput | null, input: Input): DraftInput {
  const restored = composerFromInput(input);
  return {
    text: current?.text.trim()
      ? restored.message
        ? `${restored.message}\n\n${current.text}`
        : current.text
      : restored.message,
    attachments: [...restored.attachments, ...(current?.attachments ?? [])].map((part) => ({ ...part })),
  };
}

/** Persist the returned edit draft with its acknowledgement, before exposing either to the UI. */
export function finishBranch(view: SessionView, pending: BranchRequest, input: Input | null) {
  return serializeView(view, async () => {
    if (view.disposed || view.pendingBranch !== pending) return;
    const original = inputSnapshot(view);
    const restored = input ? mergeDraft(original, input) : null;
    await commitRecovery([
      recoveryChange(operationRecord(view, 'branch'), null),
      ...(restored ? [recoveryChange(view.recovery.input, restored)] : []),
    ]);
    if (view.disposed || view.pendingBranch !== pending) return;
    view.pendingBranch = null;
    if (input && restored) {
      const latest = inputSnapshot(view);
      const draft = sameDraft(latest, original) ? restored : mergeDraft(latest, input);
      view.setComposer({ message: draft.text, attachments: draft.attachments });
    }
  });
}

export function completeSession(view: SessionView, id: string) {
  return serializeView(view, async () => {
    if (view.sessionId === id) return;
    if (view.disposed || deletedSessions.has(id)) throw new Error('会话已删除。');
    const [destination, uncertain, copy, branch] = await Promise.all([
      readRecovery('input', `${view.projectId}/${id}`),
      readRecovery('uncertain', id),
      readRecovery('copy', id),
      readRecovery('branch', id),
    ]);
    const input = inputSnapshot(view);
    // Never replace a draft already owned by another tab while attaching this creation.
    if (destination.value) throw new Error('目标会话已有恢复草稿，请刷新状态后核对。');
    await commitRecovery([
      recoveryChange(destination, input),
      recoveryChange(view.recovery.input, null),
      recoveryChange(view.recovery.create, null),
    ]);
    if (view.disposed || deletedSessions.has(id)) throw new Error('会话已删除。');
    batch(() => {
      view.recovery.input = destination;
      view.recovery.uncertain = uncertain;
      view.recovery.copy = copy;
      view.recovery.branch = branch;
      view.uncertain = uncertain.value;
      view.pendingCopy = copy.value;
      view.pendingBranch = branch.value;
      view.setTarget({ kind: 'session', id });
      sessionViews.set(id, view);
      projectViews.delete(view.projectId);
    });
  });
}

/** Invalidate synchronously, before any queued save or slow restore can publish the deleted target. */
export function forgetSessionInput(id: string, projectId?: string) {
  const pending = forgettingSessions.get(id);
  if (pending) return pending;
  deletedSessions.add(id);
  const view = findSessionView(id);
  if (view) {
    view.disposed = true;
    if (view.sessionId === null) projectViews.delete(view.projectId);
  }
  sessionViews.delete(id);
  const cleanup = (async () => {
    if (view) await view.saving;
    const project = view?.projectId ?? projectId;
    const records = await Promise.all([
      readRecovery('uncertain', id),
      readRecovery('copy', id),
      readRecovery('branch', id),
      ...(project ? [readRecovery('input', `${project}/${id}`), readRecovery('create', project)] : []),
    ]);
    const creation = records.find((record) => record.key.startsWith('ash.create.')) as
      | RecoveryRecord<'create'>
      | undefined;
    const removingCreation = creation?.value?.session_id === id;
    const changes = records
      .filter((record) => !record.key.startsWith('ash.create.') || removingCreation)
      .map((record) => recoveryChange(record, null));
    if (view?.sessionId === null) changes.push(recoveryChange(view.recovery.input, null));
    else if (removingCreation && project) {
      // A persisted creation can be deleted without ever being opened in this tab.
      const draft = await readRecovery('input', `${project}/`);
      changes.push(recoveryChange(draft, null));
    }
    await commitRecovery(changes);
  })();
  forgettingSessions.set(id, cleanup);
  const finished = () => {
    if (forgettingSessions.get(id) === cleanup) forgettingSessions.delete(id);
  };
  void cleanup.then(finished, finished);
  return cleanup;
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
