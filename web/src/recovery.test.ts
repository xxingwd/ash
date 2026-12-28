import 'fake-indexeddb/auto';
import { IDBFactory, IDBObjectStore, IDBVersionChangeEvent, forceCloseDatabase } from 'fake-indexeddb';
import { openDB, type IDBPDatabase } from 'idb';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import type { DraftInput, RecoveryKind, RecoveryValues } from './recovery';

let readRecovery: typeof import('./recovery').readRecovery;
let writeRecovery: typeof import('./recovery').writeRecovery;
let recoveryEvents: typeof import('./recovery').recoveryEvents;
let RecoveryError: typeof import('./recovery').RecoveryError;

const draft = (text = '草稿'): DraftInput => ({ text, attachments: [], mode: 'followup' });
const branchKey = 'branch:original-session:original-branch';
const fixtures: RecoveryValues = {
  flatDraft: {
    text: 'image draft',
    attachments: [
      { kind: 'image', media_type: 'image/png', data: 'YQ==' },
      { kind: 'image', media_type: 'image/webp', data: 'Yg==' },
    ],
    mode: 'inject',
    pending: {
      item: 'original-item',
      session: 'original-session',
      request: {
        kind: 'send',
        branch_id: 'original-branch',
        input_item_id: 'original-item',
        input: { content: [{ kind: 'text', text: 'original send' }] },
        mode: 'inject',
      },
    },
  },
  copy: { source_session_id: 's', session_id: 'copy' },
};
const kinds = Object.keys(fixtures) as RecoveryKind[];
let peers: IDBPDatabase[];

beforeEach(async () => {
  vi.resetModules();
  ({ readRecovery, writeRecovery, recoveryEvents, RecoveryError } = await import('./recovery'));
  vi.stubGlobal('indexedDB', new IDBFactory());
  peers = [];
  recoveryEvents.onError = vi.fn();
});
afterEach(() => {
  for (const peer of peers) peer.close();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
async function peer() {
  const db = await openDB('ash-recovery', 1, {
    upgrade(db) {
      db.createObjectStore('recovery');
    },
  });
  peers.push(db);
  return db;
}
function observePut(
  onRequest: (store: IDBObjectStore, request: IDBRequest, key: IDBValidKey | undefined) => void,
) {
  // Intentionally capture the method; the wrapper restores its receiver via apply.
  // oxlint-disable-next-line typescript/unbound-method
  const original = IDBObjectStore.prototype.put;
  return vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (
    this: IDBObjectStore,
    ...args
  ) {
    const request = original.apply(this, args);
    onRequest(this, request, args[1]);
    return request;
  });
}

// These tests exercise the production module against real IndexedDB requests/transactions,
// not an in-memory implementation of its persistence or CAS rules.
describe('recovery records', () => {
  it('persists revisions without randomUUID on non-secure HTTP origins', async () => {
    const available = crypto;
    vi.stubGlobal('crypto', { getRandomValues: available.getRandomValues.bind(available) });
    const record = await readRecovery('flatDraft', 'http-origin');
    await writeRecovery(record, draft('局域网草稿'));
    expect(record.revision).toMatch(/^[0-9a-f-]{36}$/);
    expect((await readRecovery('flatDraft', 'http-origin')).value).toEqual(draft('局域网草稿'));
  });
  it('shares one lazy connection for simultaneous reads', async () => {
    const open = vi.spyOn(indexedDB, 'open');
    expect(open).not.toHaveBeenCalled();
    const [first, second] = await Promise.all([
      readRecovery('flatDraft', 's'),
      readRecovery('flatDraft', 's'),
    ]);
    expect(open).toHaveBeenCalledTimes(1);
    expect(first).toEqual({ kind: 'flatDraft', target: 's', revision: null, value: null });
    expect(second).toEqual(first);
  });

  it('keeps exact withdrawal slots through restoration and recovery', async () => {
    const { canRestoreInput, restoreInput, draftPayload } = await import('./session-draft');
    const empty = { text: '', attachments: [], mode: 'followup' } as const;
    const receipt = {
      mode: 'steer' as const,
      input: {
        content: [
          { kind: 'text' as const, text: '文件：literal\ntext' },
          { kind: 'image' as const, media_type: 'image/png', data: 'YQ==' },
          { kind: 'text' as const, text: 'last slot' },
        ],
      },
    };
    expect(canRestoreInput({ ...empty, attachments: [], pending: fixtures.flatDraft.pending })).toBe(false);
    const restored = restoreInput({ ...empty, attachments: [] }, receipt);
    const record = await readRecovery('flatDraft', 'branch:s:b');
    await writeRecovery(record, restored);
    const saved = (await readRecovery('flatDraft', 'branch:s:b')).value!;
    expect(saved.mode).toBe('steer');
    expect(draftPayload(saved)).toEqual(receipt.input);
  });

  it.each(kinds)('reads, writes and deletes %s with a persisted revision', async (kind) => {
    const target = kind === 'copy' ? 's' : branchKey;
    const record = await readRecovery(kind, target);
    expect(record).toEqual({ kind, target, revision: null, value: null });
    await writeRecovery(record, fixtures[kind]);
    expect(record.revision).toEqual(expect.any(String));
    expect(record.value).toEqual(fixtures[kind]);
    expect(await readRecovery(kind, target)).toEqual(record);
    const revision = record.revision;
    await writeRecovery(record, null);
    expect(record.value).toBeNull();
    expect(record.revision).not.toBe(revision);
    expect(await readRecovery(kind, target)).toEqual(record);
    const db = await peer();
    expect(await db.get('recovery', `ash.${kind}.${target}`)).toEqual({
      revision: record.revision,
      value: null,
    });
  });

  it.each(['followup', 'steer', 'inject'] as const)('preserves explicit submission mode %s', async (mode) => {
    const record = await readRecovery('flatDraft', branchKey);
    const value = { ...fixtures.flatDraft, mode };
    await writeRecovery(record, value);
    expect((await readRecovery('flatDraft', branchKey)).value).toEqual(value);
  });

  it.each(kinds)('rejects a corrupt persisted %s value', async (kind) => {
    const db = await peer();
    await db.put('recovery', { revision: 'revision', value: {} }, `ash.${kind}.s`);
    await expect(readRecovery(kind, 's')).rejects.toMatchObject({ kind: 'corrupt' });
    expect(await db.get('recovery', `ash.${kind}.s`)).toEqual({ revision: 'revision', value: {} });
  });

  it('rejects malformed persisted envelopes and invalid submission modes', async () => {
    const db = await peer();
    await db.put('recovery', { value: draft() }, 'ash.flatDraft.s');
    await expect(readRecovery('flatDraft', 's')).rejects.toMatchObject({ kind: 'corrupt' });
    for (const mode of [undefined, null]) {
      const key = 'ash.flatDraft.s';
      const record = { revision: 'revision', value: { ...draft(), mode } };
      await db.put('recovery', record, key);
      await expect(readRecovery('flatDraft', 's')).rejects.toMatchObject({ kind: 'corrupt' });
      expect(await db.get('recovery', key)).toEqual(record);
    }
  });

  it('rejects a copy with the wrong source session', async () => {
    const db = await peer();
    await db.put('recovery', { revision: 'revision', value: fixtures.copy }, 'ash.copy.other');
    await expect(readRecovery('copy', 'other')).rejects.toMatchObject({ kind: 'corrupt' });
  });

  it('preserves pending start options and rejects malformed choices', async () => {
    const pending = {
      item: 'start-item',
      session: 'start-session',
      request: {
        kind: 'start' as const,
        session_id: 'start-session',
        project_id: 'project',
        model: 'test/model',
        input_item_id: 'start-item',
        input: { content: [{ kind: 'text' as const, text: 'start' }] },
        child_model: 'test/other',
        git_branch: { kind: 'new' as const, name: 'feat/new-session', base: 'refs/heads/release' },
      },
    };
    const value = {
      ...draft('start'),
      child_model: 'test/other',
      git_branch: { kind: 'new' as const, name: 'feat/new-session', base: 'refs/heads/release' },
      pending,
    };
    const record = await readRecovery('flatDraft', 'project:project');
    await writeRecovery(record, value);
    expect((await readRecovery('flatDraft', 'project:project')).value).toEqual(value);
    await writeRecovery(record, { ...draft('current'), git_branch: { kind: 'current' as const } });
    expect((await readRecovery('flatDraft', 'project:project')).value).toEqual({
      ...draft('current'),
      git_branch: { kind: 'current' },
    });
    const db = await peer();
    for (const child_model of [null, 1, '', '  ']) {
      const invalid = { ...value, child_model };
      const key = 'ash.flatDraft.project:project';
      await db.put('recovery', { revision: 'revision', value: invalid }, key);
      await expect(readRecovery('flatDraft', 'project:project')).rejects.toMatchObject({ kind: 'corrupt' });
    }
    for (const git_branch of [
      { kind: 'new', name: '' },
      { kind: 'new', name: 'feature', base: 'refs/tags/test' },
      { kind: 'new', name: 'feature', base: null },
      { kind: 'new', name: ' feat/new-session' },
      { kind: 'current', name: 'extra' },
      { kind: 'other' },
    ]) {
      const saved = { revision: 'revision', value: { ...draft('bad'), git_branch } };
      const key = 'ash.flatDraft.project:bad';
      await db.put('recovery', saved, key);
      await expect(readRecovery('flatDraft', 'project:bad')).rejects.toMatchObject({ kind: 'corrupt' });
      expect(await db.get('recovery', key)).toEqual(saved);
    }
  });

  const send = fixtures.flatDraft.pending!;
  const start = {
    ...send,
    request: {
      kind: 'start',
      session_id: send.session,
      project_id: 'project',
      model: 'test/model',
      input_item_id: send.item,
      input: send.request.input,
    },
  };
  it.each([
    [branchKey, { ...send, item: 'different' }],
    [branchKey, { ...send, request: undefined }],
    ['branch:other:original-branch', send],
    ['branch:original-session:other', send],
    ['project:other', start],
    ['project:project', send],
  ] as const)('keeps an invalid retry at %s untouched', async (target, pending) => {
    const db = await peer();
    const saved = { revision: 'revision', value: { ...fixtures.flatDraft, pending } };
    const key = 'ash.flatDraft.' + target;
    await db.put('recovery', saved, key);
    await expect(readRecovery('flatDraft', target)).rejects.toMatchObject({ kind: 'corrupt' });
    expect(await db.get('recovery', key)).toEqual(saved);
  });

  it('saves and restores an 8 MiB Base64 snapshot', async () => {
    const value: DraftInput = {
      mode: 'followup',
      text: '大图片',
      attachments: [{ kind: 'image', media_type: 'image/png', data: 'YWJj'.repeat((8 * 1024 * 1024) / 4) }],
    };
    const record = await readRecovery('flatDraft', 's');
    await writeRecovery(record, value);
    value.text = '修改调用者对象';
    expect(record.value?.text).toBe('大图片');
    vi.resetModules();
    const reloaded = await import('./recovery');
    expect((await reloaded.readRecovery('flatDraft', 's')).value).toEqual({ ...value, text: '大图片' });
  });
});

describe('atomic recovery changes', () => {
  it('publishes successful record values and revisions only after transaction completion', async () => {
    const first = await readRecovery('flatDraft', 'first');
    let completed = false;
    observePut((store) => {
      store.transaction.addEventListener('complete', () => {
        expect(first.revision).toBeNull();
        expect(first.value).toBeNull();
        completed = true;
      });
    });
    await writeRecovery(first, draft('一'));
    expect(completed).toBe(true);
    expect(first.value).toEqual(draft('一'));
    expect(first.revision).not.toBeNull();
  });

  it('detects competing records and never lets a stale save resurrect a deletion', async () => {
    const first = await readRecovery('flatDraft', 's');
    const stale = await readRecovery('flatDraft', 's');
    await writeRecovery(first, draft('保留'));
    await expect(writeRecovery(stale, draft('过期'))).rejects.toMatchObject({ kind: 'conflict' });
    expect(stale).toEqual({ kind: 'flatDraft', target: 's', revision: null, value: null });
    const beforeDeletion = await readRecovery('flatDraft', 's');
    await writeRecovery(first, null);
    await expect(writeRecovery(beforeDeletion, draft('复活'))).rejects.toMatchObject({ kind: 'conflict' });
    expect(await readRecovery('flatDraft', 's')).toEqual(first);
  });

  it('allows only one of two simultaneous CAS writes to succeed', async () => {
    const first = await readRecovery('flatDraft', 's');
    const second = await readRecovery('flatDraft', 's');
    const results = await Promise.allSettled([
      writeRecovery(first, draft('一')),
      writeRecovery(second, draft('二')),
    ]);
    expect(results.map((result) => result.status).sort()).toEqual(['fulfilled', 'rejected']);
    const rejected = results.find((result) => result.status === 'rejected');
    expect(rejected).toMatchObject({ reason: { kind: 'conflict' } });
    expect((await readRecovery('flatDraft', 's')).value).toEqual(draft('一'));
  });

  it('detects writes made by another database connection', async () => {
    const record = await readRecovery('flatDraft', 's');
    const db = await peer();
    await db.put('recovery', { revision: 'other-tab', value: draft('其他标签页') }, 'ash.flatDraft.s');
    await expect(writeRecovery(record, draft())).rejects.toMatchObject({ kind: 'conflict' });
    expect(record.revision).toBeNull();
    expect((await readRecovery('flatDraft', 's')).revision).toBe('other-tab');
  });

  it('rejects uncloneable proxies without modifying stored or in-memory records', async () => {
    const record = await readRecovery('flatDraft', 's');
    await writeRecovery(record, draft('已保存'));
    const previous = { ...record };
    await expect(writeRecovery(record, new Proxy(draft(), {}))).rejects.toMatchObject({
      kind: 'unavailable',
    });
    expect(record).toEqual(previous);
    expect(await readRecovery('flatDraft', 's')).toEqual(previous);
  });

  it('keeps memory unchanged and rolls back all writes when an actual transaction aborts', async () => {
    const first = await readRecovery('flatDraft', 'first');
    const put = observePut((store, request) => {
      request.addEventListener('success', () => store.transaction.abort());
    });
    await expect(writeRecovery(first, draft())).rejects.toMatchObject({ kind: 'unavailable' });
    put.mockRestore();
    expect(first.revision).toBeNull();
    expect((await readRecovery('flatDraft', 'first')).value).toBeNull();
  });

  it('classifies quota failures and does not publish an unsuccessful write', async () => {
    const record = await readRecovery('flatDraft', 's');
    vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(() => {
      throw new DOMException('Disk full', 'QuotaExceededError');
    });
    await expect(writeRecovery(record, draft())).rejects.toMatchObject({ kind: 'quota' });
    expect(record.revision).toBeNull();
    expect(record.value).toBeNull();
  });
});

describe('recovery database lifecycle', () => {
  it('retries after an initial open failure instead of caching a successful empty store', async () => {
    const open = vi.spyOn(indexedDB, 'open').mockImplementationOnce(() => {
      throw new DOMException('Disabled', 'SecurityError');
    });
    await expect(readRecovery('flatDraft', 's')).rejects.toMatchObject({ kind: 'unavailable' });
    expect((await readRecovery('flatDraft', 's')).value).toBeNull();
    expect(open).toHaveBeenCalledTimes(2);
  });

  it('reports blocked opening and closes the eventual connection rather than using it', async () => {
    const original = indexedDB.open.bind(indexedDB);
    const open = vi.spyOn(indexedDB, 'open').mockImplementationOnce((...args) => {
      const request = original(...args);
      queueMicrotask(() => request.dispatchEvent(new IDBVersionChangeEvent('blocked')));
      return request;
    });
    await expect(readRecovery('flatDraft', 's')).rejects.toMatchObject({ kind: 'upgrade' });
    expect(recoveryEvents.onError).toHaveBeenCalledWith(expect.any(RecoveryError));
    open.mockRestore();
    expect((await readRecovery('flatDraft', 's')).value).toBeNull();
  });

  it('closes on another connection upgrading and reports the lifecycle error', async () => {
    await readRecovery('flatDraft', 's');
    const upgraded = await openDB('ash-recovery', 2);
    peers.push(upgraded);
    expect(recoveryEvents.onError).toHaveBeenCalledWith(expect.objectContaining({ kind: 'upgrade' }));
    await expect(readRecovery('flatDraft', 's')).rejects.toMatchObject({ kind: 'upgrade' });
  });

  it('reports termination and refuses to pretend data was saved', async () => {
    // Capture the module's first connection; terminating a peer would not exercise its callback.
    const original = indexedDB.open.bind(indexedDB);
    let moduleConnection: IDBDatabase | undefined;
    vi.spyOn(indexedDB, 'open').mockImplementationOnce((...args) => {
      const request = original(...args);
      request.addEventListener('success', () => (moduleConnection = request.result));
      return request;
    });
    const record = await readRecovery('flatDraft', 's');
    const db = await peer();
    expect(moduleConnection).toBeDefined();
    const terminated = new Promise<Error>((resolve) => {
      recoveryEvents.onError = resolve;
    });
    // fake-indexeddb 6.2.8 incorrectly declares a constructor parameter; runtime expects an instance.
    forceCloseDatabase(moduleConnection as unknown as Parameters<typeof forceCloseDatabase>[0]);
    await expect(terminated).resolves.toMatchObject({ kind: 'upgrade' });
    await expect(writeRecovery(record, draft())).rejects.toMatchObject({ kind: 'upgrade' });
    expect(await db.get('recovery', 'ash.flatDraft.s')).toBeUndefined();
  });
});

it('confirmed deletion clears only the deleted session recovery records and fences stale drafts', async () => {
  const { forgetDeletedSessionRecovery } = await import('./recovery');
  const value = { text: 'draft', attachments: [], mode: 'followup' as const };
  const first = await readRecovery('flatDraft', 'branch:deleted:first');
  const second = await readRecovery('flatDraft', 'branch:deleted:second');
  const other = await readRecovery('flatDraft', 'branch:deleted-other:first');
  const project = await readRecovery('flatDraft', 'project:deleted');
  for (const record of [first, second, other, project]) await writeRecovery(record, value);
  const copy = await readRecovery('copy', 'deleted');
  await writeRecovery(copy, { source_session_id: 'deleted', session_id: 'copy' });
  await forgetDeletedSessionRecovery(['deleted']);
  expect((await readRecovery('flatDraft', 'branch:deleted:first')).value).toBeNull();
  expect((await readRecovery('flatDraft', 'branch:deleted:second')).value).toBeNull();
  expect((await readRecovery('copy', 'deleted')).value).toBeNull();
  expect((await readRecovery('flatDraft', 'branch:deleted-other:first')).value).toEqual(value);
  expect((await readRecovery('flatDraft', 'project:deleted')).value).toEqual(value);
  await expect(writeRecovery(first, value)).rejects.toMatchObject({ kind: 'conflict' });
});
