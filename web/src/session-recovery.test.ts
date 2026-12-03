import 'fake-indexeddb/auto';
import { IDBObjectStore } from 'fake-indexeddb';
import { openDB, type IDBPDatabase } from 'idb';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import * as recovery from './recovery';
import {
  readRecovery,
  writeRecovery,
  type BranchRequest,
  type DraftInput,
  type RecoveryKind,
} from './recovery';
import {
  clearOperation,
  discardLegacyCreation,
  completeSession,
  finishBranch,
  finishStart,
  finishSubmission,
  forgetSessionInput,
  messageInput,
  projectViews,
  saveInput,
  saveStart,
  saveSubmission,
  saveOperation,
  sessionViews,
  visitProject,
  visitSession,
  type SessionView,
} from './session-view';

const project = { id: 'p', directory: '/project', name: null, archived: false };
const original: DraftInput = {
  text: 'Current input',
  attachments: [{ kind: 'file', name: 'current.txt', text: 'Keep current attachment' }],
};
const restored: DraftInput = {
  text: 'Edited input',
  attachments: [{ kind: 'image', media_type: 'image/png', data: 'aW1hZ2U=' }],
};
const returnedInput = messageInput(restored.text, restored.attachments);
const merged: DraftInput = {
  text: `${restored.text}\n\n${original.text}`,
  attachments: [...restored.attachments, ...original.attachments],
};
let peers: IDBPDatabase[];

beforeEach(() => {
  peers = [];
});
afterEach(async () => {
  await Promise.all([...projectViews.values(), ...sessionViews.values()].map((view) => view.saving));
  for (const peer of peers) peer.close();
  vi.restoreAllMocks();
  const db = await openDB('ash-recovery', 1, {
    upgrade(database) {
      database.createObjectStore('recovery');
    },
  });
  await db.clear('recovery');
  db.close();
  projectViews.clear();
  sessionViews.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function delayNextRead(kind: RecoveryKind, target: string) {
  const read = recovery.readRecovery;
  let entered!: () => void;
  let release!: () => void;
  const reached = new Promise<void>((resolve) => (entered = resolve));
  const gate = new Promise<void>((resolve) => (release = resolve));
  let delayed = false;
  const spy = vi
    .spyOn(recovery, 'readRecovery')
    .mockImplementation(async <K extends RecoveryKind>(readKind: K, readTarget: string) => {
      // Delay only publication of one real, completed IndexedDB read. Cleanup reads remain independent.
      const record = await read(readKind, readTarget);
      if (!delayed && readKind === kind && readTarget === target) {
        delayed = true;
        entered();
        await gate;
      }
      return record;
    });
  return { reached, release: () => release(), restore: () => spy.mockRestore() };
}

function composer(view: SessionView): DraftInput {
  return { text: view.composer.message, attachments: view.composer.attachments.map((part) => ({ ...part })) };
}
async function session() {
  const view = await visitSession('s', project);
  view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
  await saveInput(view);
  return view;
}
async function submission(view: SessionView) {
  const pending = await saveOperation(view, 'uncertain', {
    id: 'original-message',
    session: 's',
    branch: 'original-branch',
    text: original.text,
    input: messageInput(original.text, original.attachments),
    mode: 'inject',
  });
  return pending;
}
async function branch(view: SessionView) {
  const request: BranchRequest = {
    action: 'edit',
    target: 'original-message',
    params: {
      session_id: 's',
      branch_id: 'new-branch',
      expected_revision: '42',
      item_id: 'original-message',
    },
  };
  const pending = await saveOperation(view, 'branch', request);
  return pending;
}
async function sessionBranch(sessionId: string, draft: DraftInput) {
  const view = await visitSession(sessionId, project);
  view.setComposer({ message: draft.text, attachments: structuredClone(draft.attachments) });
  await saveInput(view);
  const request: BranchRequest = {
    action: 'edit',
    target: `${sessionId}-message`,
    params: {
      session_id: sessionId,
      branch_id: `${sessionId}-new-branch`,
      expected_revision: '42',
      item_id: `${sessionId}-message`,
    },
  };
  const pending = await saveOperation(view, 'branch', request);
  return { view, pending };
}
function observePut(onPut: (store: IDBObjectStore, key: IDBValidKey | undefined) => void) {
  // Invoked below with its original receiver, not as an unbound function.
  // oxlint-disable-next-line typescript/unbound-method
  const put = IDBObjectStore.prototype.put;
  return vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (
    this: IDBObjectStore,
    ...args
  ) {
    onPut(this, args[1]);
    return put.apply(this, args);
  });
}
function failInputWrite(key: string) {
  const state = { aborted: false };
  const spy = observePut((store, target) => {
    if (target !== key) return;
    store.transaction.addEventListener('abort', () => (state.aborted = true));
    throw new DOMException('Injected storage failure', 'QuotaExceededError');
  });
  return { state, restore: () => spy.mockRestore() };
}

describe('committed operation projections', () => {
  it('projects copy, submission and branch records, retaining newer identities on stale clears', async () => {
    const view = await session();
    const copy = await saveOperation(view, 'copy', { source_session_id: 's', session_id: 'copy-1' });
    expect(view.pendingCopy).toBe(copy);
    const newerCopy = await saveOperation(view, 'copy', { source_session_id: 's', session_id: 'copy-2' });
    await clearOperation(view, 'copy', copy);
    expect(view.pendingCopy).toBe(newerCopy);
    await clearOperation(view, 'copy', newerCopy);
    expect(view.pendingCopy).toBeNull();

    const pending = await submission(view);
    expect(view.uncertain).toBe(pending);
    const request = await branch(view);
    expect(view.pendingBranch).toBe(request);
    await clearOperation(view, 'uncertain', pending);
    await clearOperation(view, 'branch', request);
    expect(view.uncertain).toBeNull();
    expect(view.pendingBranch).toBeNull();
  });

  it('does not publish a copy identity when its transaction fails', async () => {
    const view = await session();
    const fault = failInputWrite(view.recovery.copy!.key);
    await expect(
      saveOperation(view, 'copy', { source_session_id: 's', session_id: 'copy-1' }),
    ).rejects.toMatchObject({ kind: 'quota' });
    fault.restore();
    expect(view.pendingCopy).toBeNull();
    expect((await readRecovery('copy', 's')).value).toBeNull();
  });
});

describe('submission acknowledgement persistence', () => {
  it('rolls back the identity deletion when input.put fails and keeps the exact retry identity', async () => {
    const view = await session();
    const pending = await submission(view);
    const inputBefore = await readRecovery('input', 'p/s');
    const pendingBefore = await readRecovery('uncertain', 's');
    const fault = failInputWrite(view.recovery.input.key);
    await expect(finishSubmission(view, pending)).rejects.toMatchObject({ kind: 'quota' });
    expect(fault.state.aborted).toBe(true);
    fault.restore();
    expect(view.uncertain).toBe(pending);
    expect(view.recovery.uncertain?.value).toBe(pending);
    expect(composer(view)).toEqual(original);
    expect(view.recovery.input).toEqual(inputBefore);
    expect(await readRecovery('input', 'p/s')).toEqual(inputBefore);
    expect(await readRecovery('uncertain', 's')).toEqual(pendingBefore);
  });

  it('clears the persisted draft and identity in one completed transaction before clearing the composer', async () => {
    const view = await session();
    const pending = await submission(view);
    const transactions = new Set<IDBTransaction>();
    const put = observePut((store) => {
      transactions.add(store.transaction);
      expect(view.uncertain).toBe(pending);
      expect(composer(view)).toEqual(original);
    });
    await finishSubmission(view, pending);
    expect(put).toHaveBeenCalledTimes(2);
    expect(transactions.size).toBe(1);
    put.mockRestore();
    expect(view.uncertain).toBeNull();
    expect(composer(view)).toEqual({ text: '', attachments: [] });
    expect((await readRecovery('uncertain', 's')).value).toBeNull();
    expect((await readRecovery('input', 'p/s')).value).toBeNull();
    sessionViews.clear();
    const reloaded = await visitSession('s', project);
    expect(reloaded.uncertain).toBeNull();
    expect(composer(reloaded)).toEqual({ text: '', attachments: [] });
  });

  it('preserves a newer draft while confirming the original submission', async () => {
    const view = await session();
    const pending = await submission(view);
    view.setComposer('message', 'New unsent input');
    await finishSubmission(view, pending);
    expect(view.uncertain).toBeNull();
    expect(view.composer.message).toBe('New unsent input');
    expect((await readRecovery('input', 'p/s')).value).toEqual({ ...original, text: 'New unsent input' });
    expect((await readRecovery('uncertain', 's')).value).toBeNull();
  });

  it('preserves an added attachment even when the submitted text is unchanged', async () => {
    const view = await session();
    const pending = await submission(view);
    const attachments = [...structuredClone(original.attachments), ...structuredClone(restored.attachments)];
    view.setComposer('attachments', attachments);
    await finishSubmission(view, pending);
    expect(view.uncertain).toBeNull();
    expect(composer(view)).toEqual({ text: original.text, attachments });
    expect((await readRecovery('input', 'p/s')).value).toEqual({ text: original.text, attachments });
    expect((await readRecovery('uncertain', 's')).value).toBeNull();
  });

  it('does not resurrect the old draft when autosave is queued during acknowledgement', async () => {
    const view = await session();
    const pending = await submission(view);
    let autosave: Promise<void> | undefined;
    const put = observePut((_store, key) => {
      if (key === view.recovery.uncertain?.key && !autosave) {
        expect(composer(view)).toEqual(original);
        autosave = saveInput(view);
      }
    });
    await finishSubmission(view, pending);
    expect(autosave).toBeDefined();
    await autosave;
    put.mockRestore();
    expect(composer(view)).toEqual({ text: '', attachments: [] });
    expect((await readRecovery('input', 'p/s')).value).toBeNull();
    expect((await readRecovery('uncertain', 's')).value).toBeNull();
  });
});

describe('branch acknowledgement persistence', () => {
  it('retains the original pending branch and draft if saving the returned edit fails', async () => {
    const view = await session();
    const pending = await branch(view);
    const inputBefore = await readRecovery('input', 'p/s');
    const pendingBefore = await readRecovery('branch', 's');
    const fault = failInputWrite(view.recovery.input.key);
    await expect(finishBranch(view, pending, returnedInput)).rejects.toMatchObject({ kind: 'quota' });
    expect(fault.state.aborted).toBe(true);
    fault.restore();
    expect(view.pendingBranch).toBe(pending);
    expect(view.recovery.branch?.value).toBe(pending);
    expect(composer(view)).toEqual(original);
    expect(await readRecovery('input', 'p/s')).toEqual(inputBefore);
    expect(await readRecovery('branch', 's')).toEqual(pendingBefore);
    // Retry the same production operation, not a newly allocated branch request.
    await finishBranch(view, pending, returnedInput);
    expect(view.pendingBranch).toBeNull();
    expect(composer(view)).toEqual(merged);
    expect((await readRecovery('input', 'p/s')).value).toEqual(merged);
    expect((await readRecovery('branch', 's')).value).toBeNull();
  });

  it('atomically applies the edit draft once and ignores repeated acknowledgement of the same request', async () => {
    const view = await session();
    const pending = await branch(view);
    const transactions = new Set<IDBTransaction>();
    const put = observePut((store) => {
      transactions.add(store.transaction);
      expect(view.pendingBranch).toBe(pending);
      expect(composer(view)).toEqual(original);
    });
    await finishBranch(view, pending, returnedInput);
    expect(put).toHaveBeenCalledTimes(2);
    expect(transactions.size).toBe(1);
    expect(composer(view)).toEqual(merged);
    const saved = await readRecovery('input', 'p/s');
    put.mockClear();
    await finishBranch(view, pending, returnedInput);
    expect(put).not.toHaveBeenCalled();
    expect(composer(view)).toEqual(merged);
    expect(await readRecovery('input', 'p/s')).toEqual(saved);
    expect((await readRecovery('branch', 's')).value).toBeNull();
  });

  it('acknowledges only the branch request owned by the original session view', async () => {
    const first = await sessionBranch('branch-owner-a', original);
    const secondDraft: DraftInput = { text: 'Second session draft', attachments: [] };
    const second = await sessionBranch('branch-owner-b', secondDraft);
    const secondPending = second.view.pendingBranch;

    await finishBranch(first.view, first.pending, returnedInput);

    expect(first.view.pendingBranch).toBeNull();
    expect(composer(first.view)).toEqual(merged);
    expect((await readRecovery('branch', 'branch-owner-a')).value).toBeNull();
    expect((await readRecovery('input', 'p/branch-owner-a')).value).toEqual(merged);

    expect(second.view.pendingBranch).toBe(secondPending);
    expect(composer(second.view)).toEqual(secondDraft);
    expect((await readRecovery('branch', 'branch-owner-b')).value).toEqual(secondPending);
    expect((await readRecovery('input', 'p/branch-owner-b')).value).toEqual(secondDraft);
    expect(sessionViews.get('branch-owner-b')).toBe(second.view);
  });

  it('ignores a completed request that belongs to another session view', async () => {
    const first = await sessionBranch('stale-branch-a', original);
    const secondDraft: DraftInput = { text: 'Second session draft', attachments: [] };
    const second = await sessionBranch('stale-branch-b', secondDraft);
    const firstPending = first.view.pendingBranch;
    const secondPending = second.view.pendingBranch;
    const firstRecord = await readRecovery('branch', 'stale-branch-a');
    const secondRecord = await readRecovery('branch', 'stale-branch-b');

    await finishBranch(first.view, second.pending, returnedInput);

    expect(first.view.pendingBranch).toBe(firstPending);
    expect(second.view.pendingBranch).toBe(secondPending);
    expect(composer(first.view)).toEqual(original);
    expect(composer(second.view)).toEqual(secondDraft);
    expect(await readRecovery('branch', 'stale-branch-a')).toEqual(firstRecord);
    expect(await readRecovery('branch', 'stale-branch-b')).toEqual(secondRecord);
    expect((await readRecovery('input', 'p/stale-branch-a')).value).toEqual(original);
    expect((await readRecovery('input', 'p/stale-branch-b')).value).toEqual(secondDraft);
  });

  it('keeps the returned edit when an old autosave is queued before the composer is updated', async () => {
    const view = await session();
    const pending = await branch(view);
    let autosave: Promise<void> | undefined;
    const put = observePut((_store, key) => {
      if (key === view.recovery.branch?.key && !autosave) autosave = saveInput(view);
    });
    await finishBranch(view, pending, returnedInput);
    expect(autosave).toBeDefined();
    await autosave;
    put.mockRestore();
    expect(composer(view)).toEqual(merged);
    expect((await readRecovery('input', 'p/s')).value).toEqual(merged);
  });
});

function creationRequest(view: SessionView) {
  const target = view.target();
  if (target.kind !== 'creating') throw new Error('missing creation');
  return target.request;
}

async function creation() {
  const view = await visitProject(project);
  view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
  await saveInput(view);
  const request = await saveOperation(view, 'create', {
    session_id: 'destination',
    project_id: project.id,
    model: 'fixture/model',
    input_item_id: 'first',
    input: messageInput('Previously sent', []),
  });
  view.setTarget({ kind: 'creating', request });
  return view;
}

describe('creation draft transfer', () => {
  it('does not replace a destination draft already committed by another connection', async () => {
    const view = await creation();
    const sourceBefore = await readRecovery('input', 'p/');
    const createBefore = await readRecovery('create', 'p');
    const peer = await openDB('ash-recovery', 1);
    peers.push(peer);
    const destination = { revision: 'other-tab', value: restored };
    await peer.put('recovery', destination, 'ash.input.p/destination');
    await expect(completeSession(view, 'destination', creationRequest(view))).rejects.toThrow(
      '目标会话已有恢复草稿',
    );
    expect(await peer.get('recovery', 'ash.input.p/destination')).toEqual(destination);
    expect(await readRecovery('input', 'p/')).toEqual(sourceBefore);
    expect(await readRecovery('create', 'p')).toEqual(createBefore);
    expect(view.target().kind).toBe('creating');
    expect(projectViews.get('p')).toBe(view);
    expect(sessionViews.has('destination')).toBe(false);
    expect(composer(view)).toEqual(original);
  });

  it('rolls back the destination write if clearing the source draft fails', async () => {
    const view = await creation();
    const sourceBefore = await readRecovery('input', 'p/');
    const createBefore = await readRecovery('create', 'p');
    const fault = failInputWrite(view.recovery.input.key);
    await expect(completeSession(view, 'destination', creationRequest(view))).rejects.toMatchObject({
      kind: 'quota',
    });
    expect(fault.state.aborted).toBe(true);
    fault.restore();
    expect((await readRecovery('input', 'p/destination')).revision).toBeNull();
    expect(await readRecovery('input', 'p/')).toEqual(sourceBefore);
    expect(await readRecovery('create', 'p')).toEqual(createBefore);
    expect(view.target().kind).toBe('creating');
    expect(composer(view)).toEqual(original);
    await completeSession(view, 'destination', creationRequest(view));
    expect(view.sessionId).toBe('destination');
    expect((await readRecovery('input', 'p/destination')).value).toEqual(original);
    expect((await readRecovery('input', 'p/')).value).toBeNull();
    expect((await readRecovery('create', 'p')).value).toBeNull();
  });
});

describe('atomic ordinary submission', () => {
  const pending = {
    id: 'atomic-input',
    session: 's',
    branch: 's-branch',
    text: original.text,
    input: messageInput(original.text, original.attachments),
    mode: 'followup' as const,
  };
  it('persists the draft and identity in one transaction', async () => {
    const view = await visitSession('s', project);
    view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
    const transactions = new Set<IDBTransaction>();
    const put = observePut((store) => transactions.add(store.transaction));
    await saveSubmission(view, pending);
    expect(transactions.size).toBe(1);
    expect(put).toHaveBeenCalledTimes(2);
    put.mockRestore();
    expect((await readRecovery('input', 'p/s')).value).toEqual(original);
    expect((await readRecovery('uncertain', 's')).value).toEqual(pending);
  });
  it('aborts the draft and identity together when the identity write fails', async () => {
    const view = await visitSession('s', project);
    view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
    const fault = failInputWrite('ash.uncertain.s');
    await expect(saveSubmission(view, pending)).rejects.toMatchObject({ kind: 'quota' });
    fault.restore();
    expect(fault.state.aborted).toBe(true);
    expect((await readRecovery('input', 'p/s')).value).toBeNull();
    expect((await readRecovery('uncertain', 's')).value).toBeNull();
    expect(composer(view)).toEqual(original);
  });
});

describe('atomic start recovery', () => {
  const request = {
    session_id: 'atomic-destination',
    project_id: project.id,
    model: 'fixture/model',
    input_item_id: 'first-input',
    input: messageInput(original.text, original.attachments),
  };

  it('rolls back the draft when the start identity cannot commit', async () => {
    const view = await visitProject(project);
    view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
    const fault = failInputWrite('ash.create.p');
    await expect(saveStart(view, request)).rejects.toMatchObject({ kind: 'quota' });
    fault.restore();
    expect((await readRecovery('input', 'p/')).value).toBeNull();
    expect((await readRecovery('create', 'p')).value).toBeNull();
    expect(composer(view)).toEqual(original);
  });

  it('preserves edits typed after persisting the first input', async () => {
    const view = await visitProject(project);
    view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
    await saveStart(view, request);
    view.setComposer({ message: restored.text, attachments: structuredClone(restored.attachments) });
    expect(await finishStart(view, request)).toBe(view);
    expect((await readRecovery('create', 'p')).value).toBeNull();
    expect((await readRecovery('input', `p/${request.session_id}`)).value).toEqual(restored);
  });

  it.each([false, true])(
    'keeps the project draft after deleting a pending start (opened=%s)',
    async (opened) => {
      const id = `late-ack-start-${opened}`;
      const start = { ...request, session_id: id };
      const view = await visitProject(project);
      view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
      await saveStart(view, start);
      view.setTarget({ kind: 'creating', request: start });
      if (opened) {
        const destination = await visitSession(id, project);
        destination.setComposer('message', 'Discard only the deleted conversation draft');
        await saveInput(destination);
      }
      view.setComposer({ message: restored.text, attachments: structuredClone(restored.attachments) });
      await saveInput(view);

      await forgetSessionInput(id, project.id);
      await expect(finishStart(view, start)).rejects.toThrow('会话已删除');
      expect(await visitProject(project)).toBe(view);
      expect(view.target()).toEqual({ kind: 'project' });
      expect(composer(view)).toEqual(restored);
      expect((await readRecovery('input', 'p/')).value).toEqual(restored);
      expect((await readRecovery('input', `p/${id}`)).value).toBeNull();
      expect((await readRecovery('create', 'p')).value).toBeNull();
      expect(sessionViews.has(id)).toBe(false);

      view.setComposer('message', 'A fresh first message');
      const next = { ...request, session_id: `next-after-${id}` };
      await saveStart(view, next);
      expect((await readRecovery('create', 'p')).value).toEqual(next);
    },
  );

  it('keeps the draft if deletion arrives during the first acknowledgement transfer', async () => {
    const id = 'deleted-during-start-transfer';
    const start = { ...request, session_id: id };
    const view = await visitProject(project);
    view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
    await saveStart(view, start);
    view.setTarget({ kind: 'creating', request: start });
    view.setComposer({ message: restored.text, attachments: structuredClone(restored.attachments) });
    let deletion: Promise<void> | undefined;
    const put = observePut((_store, key) => {
      if (key === `ash.input.p/${id}` && !deletion) deletion = forgetSessionInput(id, project.id);
    });
    await expect(finishStart(view, start)).rejects.toThrow('会话已删除');
    expect(deletion).toBeDefined();
    await deletion;
    put.mockRestore();
    expect((await readRecovery('input', 'p/')).value).toEqual(restored);
    expect((await readRecovery('input', `p/${id}`)).value).toBeNull();
    expect(sessionViews.has(id)).toBe(false);
  });

  it('does not treat an existing conversation as acknowledgement of its initial input', async () => {
    const view = await visitProject(project);
    view.setComposer('message', original.text);
    await saveStart(view, request);
    const opened = await visitSession(request.session_id, project);
    expect(opened).not.toBe(view);
    expect((await readRecovery('create', 'p')).value).toEqual(request);
    opened.setComposer('message', 'Draft in the opened conversation');
    await saveInput(opened);
    expect(await finishStart(view, request)).toBe(opened);
    expect(opened.composer.message).toBe('Draft in the opened conversation');
    expect((await readRecovery('create', 'p')).value).toBeNull();
  });
});

describe('deleted first-send target', () => {
  it.each([false, true])(
    'preserves a newer project draft after deletion and a late ACK (opened=%s)',
    async (opened) => {
      const view = await visitProject(project);
      const request = {
        session_id: `newer-late-ack-start-${opened}`,
        project_id: 'p',
        model: 'fixture/model',
        input_item_id: 'first',
        input: messageInput(original.text, original.attachments),
      };
      view.setComposer({ message: original.text, attachments: structuredClone(original.attachments) });
      await saveStart(view, request);
      view.setTarget({ kind: 'creating', request });
      if (opened) await visitSession(request.session_id, project);
      view.setComposer({ message: restored.text, attachments: structuredClone(restored.attachments) });
      await saveInput(view);
      await forgetSessionInput(request.session_id, 'p');
      await expect(finishStart(view, request)).rejects.toThrow('会话已删除');
      expect((await readRecovery('input', 'p/')).value).toEqual(restored);
      expect(composer(view)).toEqual(restored);
      expect((await readRecovery('create', 'p')).value).toBeNull();
    },
  );
});

describe('unsupported creation isolation', () => {
  it('opens the draft and clears only the reviewed creation after confirmation', async () => {
    const peer = await openDB('ash-recovery', 1, {
      upgrade(db) {
        db.createObjectStore('recovery');
      },
    });
    peers.push(peer);
    const legacy = {
      revision: 'legacy',
      value: { session_id: 'old', project_id: 'p', model: 'fixture/model' },
    };
    const draft = { revision: 'draft', value: original };
    const other = { revision: 'other', value: { source_session_id: 's', session_id: 'copy' } };
    await peer.put('recovery', legacy, 'ash.create.p');
    await peer.put('recovery', draft, 'ash.input.p/');
    await peer.put('recovery', other, 'ash.copy.s');
    const view = await visitProject(project);
    expect(composer(view)).toEqual(original);
    expect(view.target()).toEqual({ kind: 'project' });
    expect(view.legacyCreation()).toEqual(legacy);
    expect(await peer.get('recovery', 'ash.create.p')).toEqual(legacy);
    await discardLegacyCreation(view, view.legacyCreation()!);
    expect(view.legacyCreation()).toBeNull();
    expect((await peer.get('recovery', 'ash.create.p')).value).toBeNull();
    expect(await peer.get('recovery', 'ash.input.p/')).toEqual(draft);
    expect(await peer.get('recovery', 'ash.copy.s')).toEqual(other);
    expect(composer(view)).toEqual(original);
  });

  it('refuses stale confirmation after another tab updates the creation', async () => {
    const peer = await openDB('ash-recovery', 1, {
      upgrade(db) {
        db.createObjectStore('recovery');
      },
    });
    peers.push(peer);
    await peer.put(
      'recovery',
      { revision: 'old', value: { session_id: 'old', project_id: 'p', model: 'm' } },
      'ash.create.p',
    );
    const view = await visitProject(project);
    const expected = view.legacyCreation()!;
    const newer = {
      revision: 'new',
      value: {
        session_id: 'new',
        project_id: 'p',
        model: 'm',
        input_item_id: 'first',
        input: messageInput('new', []),
      },
    };
    await peer.put('recovery', newer, 'ash.create.p');
    await expect(discardLegacyCreation(view, expected)).rejects.toMatchObject({ kind: 'conflict' });
    expect(await peer.get('recovery', 'ash.create.p')).toEqual(newer);
    expect(view.legacyCreation()).toBe(expected);
  });
});

describe('delayed preparation and deletion', () => {
  it.each(['project', 'session'] as const)(
    'publishes a %s view only after preparation completes',
    async (kind) => {
      const id = 'slow-preparation';
      const target = kind === 'project' ? 'p/' : `p/${id}`;
      await writeRecovery(await readRecovery('input', target), original);
      const delayed = delayNextRead('input', target);
      const first = kind === 'project' ? visitProject(project) : visitSession(id, project);
      await delayed.reached;
      const second = kind === 'project' ? visitProject(project) : visitSession(id, project);
      expect(projectViews.size).toBe(0);
      expect(sessionViews.size).toBe(0);
      delayed.release();
      const [a, b] = await Promise.all([first, second]);
      delayed.restore();
      expect(a).toBe(b);
      expect(composer(a)).toEqual(original);
      expect(kind === 'project' ? projectViews.get('p') : sessionViews.get(id)).toBe(a);
    },
  );

  it.each(['project', 'session'] as const)(
    'does not revive a deleted target when delayed %s restoration finishes',
    async (kind) => {
      const id = `deleted-during-${kind}-restore`;
      const target = kind === 'project' ? 'p/' : `p/${id}`;
      await writeRecovery(await readRecovery('input', target), original);
      if (kind === 'project') {
        await writeRecovery(await readRecovery('create', 'p'), {
          session_id: id,
          project_id: 'p',
          model: 'fixture/model',
          input_item_id: 'first',
          input: messageInput(original.text, original.attachments),
        });
      }
      const delayed = delayNextRead('input', target);
      const restoring = kind === 'project' ? visitProject(project) : visitSession(id, project);
      await delayed.reached;
      expect(projectViews.size).toBe(0);
      expect(sessionViews.size).toBe(0);
      await forgetSessionInput(id, 'p');
      delayed.release();
      if (kind === 'project') {
        const view = await restoring;
        expect(view.target()).toEqual({ kind: 'project' });
        expect(composer(view)).toEqual(original);
        expect((await readRecovery('create', 'p')).value).toBeNull();
        expect((await readRecovery('input', target)).value).toEqual(original);
      } else {
        await expect(restoring).rejects.toThrow('会话已删除');
        expect((await readRecovery('input', target)).value).toBeNull();
      }
      delayed.restore();
      expect(sessionViews.has(id)).toBe(false);
      await expect(visitSession(id, project)).rejects.toThrow('会话已删除');
    },
  );

  it('shares pending duplicate deletion and clears an unvisited creation without touching the project input', async () => {
    const id = 'duplicate-delete';
    await writeRecovery(await readRecovery('input', 'p/'), original);
    await writeRecovery(await readRecovery('create', 'p'), {
      session_id: id,
      project_id: 'p',
      model: 'fixture/model',
      input_item_id: 'first',
      input: messageInput(original.text, original.attachments),
    });
    const draft = await readRecovery('input', 'p/');
    const delayed = delayNextRead('create', 'p');
    const transactions = new Set<IDBTransaction>();
    const put = observePut((store) => transactions.add(store.transaction));
    const first = forgetSessionInput(id, 'p');
    await delayed.reached;
    const second = forgetSessionInput(id, 'p');
    expect(second).toBe(first);
    expect(projectViews.size).toBe(0);
    expect(sessionViews.size).toBe(0);
    delayed.release();
    await Promise.all([first, second]);
    delayed.restore();
    expect(transactions.size).toBe(1);
    expect(put).toHaveBeenCalledTimes(5);
    put.mockRestore();
    expect(await readRecovery('input', 'p/')).toEqual(draft);
    const creation = await readRecovery('create', 'p');
    expect(creation.revision).not.toBeNull();
    expect(creation.value).toBeNull();
  });
});
