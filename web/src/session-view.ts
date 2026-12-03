import { facts } from './state';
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
  type StartRequest,
  type DraftInput,
  type RecoveryRecord,
  type RecoveryValues,
  RecoveryError,
  readProjectCreation,
  clearLegacyCreation,
  type LegacyCreationRecord,
} from './recovery';

import { composerFromInput, messageInput, type ComposerAttachment } from './composer-input';
export { messageInput, composerFromInput, type ComposerAttachment } from './composer-input';
export type { BranchAction } from './recovery';

type SessionActionKind = BranchAction | 'cancel' | 'compact';
type OperationKind = 'create' | 'uncertain' | 'copy' | 'branch';
type ViewRecovery = {
  input: RecoveryRecord<'input'>;
  create: RecoveryRecord<'create'> | null;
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
  | { kind: 'creating'; request: StartRequest }
  | { kind: 'session'; id: string };

export type SessionView = ReturnType<typeof createSessionView>;
function createSessionView(
  project: Project,
  sessionId: string | null,
  recovery: ViewRecovery,
  legacy: LegacyCreationRecord | null,
) {
  const [legacyCreation, setLegacyCreation] = createSignal(legacy);
  const request = recovery.create?.value;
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
    get content() {
      const id = currentSessionId();
      return id === null ? undefined : facts.content(id);
    },
    get details() {
      return this.content?.details;
    },
    get key() {
      return `${project.id}/${currentSessionId() ?? ''}`;
    },
    composer,
    setComposer,
    draftModel: sessionId === null ? (saved?.model ?? null) : null,
    get uncertain() {
      return recovery.uncertain?.value ?? null;
    },
    get pendingCopy() {
      return recovery.copy?.value ?? null;
    },
    get pendingBranch() {
      return recovery.branch?.value ?? null;
    },
    recovery,
    legacyCreation,
    setLegacyCreation,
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
// Directory mutations coordinate only their affected session IDs.
export const sessionMutations = new Set<string>();
const preparingProjects = new Map<string, Promise<SessionView>>();
const preparingSessions = new Map<string, Promise<SessionView>>();
const deletedSessions = new Set<string>();
const forgettingSessions = new Map<string, Promise<void>>();

async function loadView(project: Project, sessionId: string | null) {
  const [input, create, uncertain, copy, branch] = await Promise.all([
    readRecovery('input', `${project.id}/${sessionId ?? ''}`),
    sessionId === null ? readProjectCreation(project.id) : null,
    sessionId ? readRecovery('uncertain', sessionId) : null,
    sessionId ? readRecovery('copy', sessionId) : null,
    sessionId ? readRecovery('branch', sessionId) : null,
  ]);
  return createSessionView(
    project,
    sessionId,
    { input, create: create?.kind === 'current' ? create.record : null, uncertain, copy, branch },
    create?.kind === 'legacy' ? create.record : null,
  );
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
    let view = await loadView(project, null);
    // A project draft can outlive a creation observed by a slow IndexedDB read.
    for (let current = view.target(); current.kind === 'creating'; current = view.target()) {
      if (!deletedSessions.has(current.request.session_id)) break;
      const cleanup = forgettingSessions.get(current.request.session_id);
      if (cleanup) await cleanup;
      const refreshed = await loadView(project, null);
      const target = refreshed.target();
      if (target.kind === 'creating' && target.request.session_id === current.request.session_id)
        throw new Error('会话已删除，不能恢复原创建操作。');
      view = refreshed;
    }
    projectViews.set(project.id, view);
    return view;
  });
}

function findCreatingView(id: string) {
  return [...projectViews.values()].find((view) => {
    const target = view.target();
    return target.kind === 'creating' && target.request.session_id === id;
  });
}

export function findSessionView(id: string) {
  return sessionViews.get(id) ?? findCreatingView(id);
}

export async function visitSession(id: string, project: Project): Promise<SessionView> {
  if (deletedSessions.has(id)) throw new Error('会话已删除。');
  const existing = sessionViews.get(id);
  if (existing) return existing;
  return prepareOnce(preparingSessions, id, async () => {
    const view = await loadView(project, id);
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

export function discardLegacyCreation(view: SessionView, expected: LegacyCreationRecord) {
  return serializeView(view, async () => {
    if (view.disposed || view.legacyCreation() !== expected) throw new Error('恢复记录已变化，请刷新核对。');
    const record = await clearLegacyCreation(view.projectId, expected);
    view.recovery.create = record;
    view.setLegacyCreation(null);
  });
}

export async function saveStart(view: SessionView, request: StartRequest) {
  await serializeView(view, async () => {
    if (view.disposed) throw new Error('会话已删除，不能提交操作。');
    await commitRecovery([
      recoveryChange(view.recovery.input, inputSnapshot(view)),
      recoveryChange(operationRecord(view, 'create'), request),
    ]);
  });
  if (view.disposed) throw new Error('会话已删除，不能提交操作。');
}

export async function saveSubmission(view: SessionView, submission: Submission) {
  await serializeView(view, async () => {
    if (view.disposed) throw new Error('会话已删除，不能提交操作。');
    await commitRecovery([
      recoveryChange(view.recovery.input, inputSnapshot(view)),
      recoveryChange(operationRecord(view, 'uncertain'), submission),
    ]);
  });
  if (view.disposed) throw new Error('会话已删除，不能提交操作。');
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

function matchesInput(draft: DraftInput | null, input: Input) {
  if (!draft) return false;
  const current = messageInput(draft.text, draft.attachments);
  return (
    current.content.length === input.content.length &&
    current.content.every((part, index) => {
      const saved = input.content[index];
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
    const unchanged = input?.text === pending.text && matchesInput(input, pending.input);
    await commitRecovery([
      recoveryChange(operationRecord(view, 'uncertain'), null),
      recoveryChange(view.recovery.input, unchanged ? null : input),
    ]);
    if (view.disposed) return;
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
    if (view.disposed) return;
    if (input && restored) {
      const latest = inputSnapshot(view);
      const draft = sameDraft(latest, original) ? restored : mergeDraft(latest, input);
      view.setComposer({ message: draft.text, attachments: draft.attachments });
    }
  });
}

export async function finishStart(view: SessionView, request: StartRequest) {
  const id = request.session_id;
  await preparingSessions.get(id);
  return prepareOnce(preparingSessions, id, async () => {
    const existing = sessionViews.get(id);
    if (existing) {
      // This conversation may already own a different draft (e.g. opened after a lost ACK).
      await serializeView(view, async () => {
        if (view.disposed || deletedSessions.has(id)) throw new Error('会话已删除。');
        const input = inputSnapshot(view);
        const sent = matchesInput(input, request.input);
        await commitRecovery([
          recoveryChange(view.recovery.input, sent ? null : input),
          recoveryChange(operationRecord(view, 'create'), null),
        ]);
        if (deletedSessions.has(id)) {
          if (sent) await writeRecovery(view.recovery.input, inputSnapshot(view));
          throw new Error('会话已删除。');
        }
        if (view.disposed) throw new Error('会话已删除。');
        if (sent && sameDraft(inputSnapshot(view), input)) view.setComposer({ message: '', attachments: [] });
        view.setTarget({ kind: 'project' });
      });
      return existing;
    }
    await completeSession(view, id, request);
    return view;
  });
}

export function completeSession(view: SessionView, id: string, start: StartRequest) {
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
    const sent = matchesInput(input, start.input);
    const remaining = input ? { text: input.text, attachments: input.attachments } : null;
    // Never replace a draft already owned by another tab while attaching this creation.
    if (destination.value) throw new Error('目标会话已有恢复草稿，请刷新状态后核对。');
    await commitRecovery([
      recoveryChange(destination, sent ? null : remaining),
      recoveryChange(view.recovery.input, null),
      recoveryChange(operationRecord(view, 'create'), null),
    ]);
    // Deletion may arrive during the transfer transaction. Keep the project draft
    // before the queued deletion discards the destination's records.
    if (deletedSessions.has(id)) {
      await writeRecovery(view.recovery.input, inputSnapshot(view));
      throw new Error('会话已删除。');
    }
    if (view.disposed) throw new Error('会话已删除。');
    batch(() => {
      if (sent && sameDraft(inputSnapshot(view), input)) view.setComposer({ message: '', attachments: [] });
      view.recovery.input = destination;
      view.recovery.uncertain = uncertain;
      view.recovery.copy = copy;
      view.recovery.branch = branch;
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
  const view = sessionViews.get(id);
  const creating = findCreatingView(id);
  const project = view?.projectId ?? creating?.projectId ?? projectId;
  if (view) view.disposed = true;
  sessionViews.delete(id);
  const remove = async () => {
    if (view) await view.saving;
    const [uncertain, copy, branch, input, creation] = await Promise.all([
      readRecovery('uncertain', id),
      readRecovery('copy', id),
      readRecovery('branch', id),
      project ? readRecovery('input', `${project}/${id}`) : undefined,
      project
        ? readRecovery('create', project).catch((error: unknown) => {
            if (error instanceof RecoveryError && (error.kind === 'corrupt' || error.kind === 'unsupported'))
              return undefined;
            throw error;
          })
        : undefined,
    ]);
    await commitRecovery([
      recoveryChange(uncertain, null),
      recoveryChange(copy, null),
      recoveryChange(branch, null),
      ...(input ? [recoveryChange(input, null)] : []),
      ...(creation?.value?.session_id === id ? [recoveryChange(creation, null)] : []),
    ]);
    if (creating && creation?.value === null) creating.recovery.create = creation;
  };
  const cleanup = creating ? serializeView(creating, remove) : remove();
  forgettingSessions.set(id, cleanup);
  if (creating) {
    // The project still owns its draft and can start again without waiting for the old RPC.
    creating.inflight.send = null;
    creating.setTarget({ kind: 'project' });
  }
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
