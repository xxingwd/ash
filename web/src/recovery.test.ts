import 'fake-indexeddb/auto';
import { IDBFactory, IDBObjectStore, IDBVersionChangeEvent, forceCloseDatabase } from 'fake-indexeddb';
import { openDB, type IDBPDatabase } from 'idb';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import {
  closeRecovery,
  commitRecovery,
  readRecovery,
  recoveryChange,
  recoveryEvents,
  RecoveryError,
  writeRecovery,
  type BranchRequest,
  type DraftInput,
  type RecoveryKind,
  type RecoveryValues,
} from './recovery';

const draft = (text = '草稿'): DraftInput => ({ text, attachments: [] });
const fixtures: RecoveryValues = {
  input: draft(),
  uncertain: {
    id: 'message',
    session: 's',
    branch: 'branch',
    text: '发送',
    input: { content: [{ kind: 'text', text: '发送' }] },
    mode: 'followup',
  },
  create: { project_id: 's', session_id: 'new-session', model: 'provider/model' },
  copy: { source_session_id: 's', session_id: 'copy' },
  branch: {
    action: 'edit',
    target: 'message',
    params: { session_id: 's', branch_id: 'new-branch', item_id: 'message', expected_revision: '42' },
  },
};
const branchBase = { session_id: 's', branch_id: 'original-branch', expected_revision: '42' };
const branchRequests: BranchRequest[] = [
  {
    action: 'fork',
    target: 'turn',
    params: { ...branchBase, after_cursor: { kind: 'end_of_turn', turn_id: 'turn' } },
  },
  {
    action: 'fork',
    target: 'turn',
    params: { ...branchBase, after_cursor: { kind: 'through_item', turn_id: 'turn', item_id: 'step' } },
  },
  fixtures.branch,
  {
    action: 'regenerate',
    target: 'turn',
    params: { ...branchBase, turn_id: 'turn', input_item_id: 'original-input' },
  },
  { action: 'select', target: branchBase.branch_id, params: branchBase },
];
const kinds = Object.keys(fixtures) as RecoveryKind[];
let legacy: Map<string, string>;
let peers: IDBPDatabase[];

beforeEach(() => {
  vi.stubGlobal('indexedDB', new IDBFactory());
  legacy = new Map();
  peers = [];
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => legacy.get(key) ?? null,
    removeItem: (key: string) => legacy.delete(key),
  });
  recoveryEvents.onError = vi.fn();
});
afterEach(async () => {
  await closeRecovery();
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
    const record = await readRecovery('input', 'http-origin');
    await writeRecovery(record, draft('局域网草稿'));
    expect(record.revision).toMatch(/^[0-9a-f-]{36}$/);
    expect((await readRecovery('input', 'http-origin')).value).toEqual(draft('局域网草稿'));
  });
  it('shares one lazy connection and does not overwrite a concurrently migrated record', async () => {
    const open = vi.spyOn(indexedDB, 'open');
    legacy.set('ash.input.s', JSON.stringify(draft()));
    expect(open).not.toHaveBeenCalled();
    const [first, second] = await Promise.all([readRecovery('input', 's'), readRecovery('input', 's')]);
    expect(open).toHaveBeenCalledTimes(1);
    expect(first.revision).not.toBeNull();
    expect(second).toEqual(first);
    expect(legacy.has('ash.input.s')).toBe(false);
  });

  it.each(kinds)('reads, writes and deletes %s with a persisted revision', async (kind) => {
    const record = await readRecovery(kind, 's');
    expect(record).toEqual({ key: `ash.${kind}.s`, revision: null, value: null });
    await writeRecovery(record, fixtures[kind]);
    expect(record.revision).toEqual(expect.any(String));
    expect(record.value).toEqual(fixtures[kind]);
    expect(await readRecovery(kind, 's')).toEqual(record);
    const revision = record.revision;
    await writeRecovery(record, null);
    expect(record.value).toBeNull();
    expect(record.revision).not.toBe(revision);
    expect(await readRecovery(kind, 's')).toEqual(record);
    const db = await peer();
    expect(await db.get('recovery', record.key)).toEqual({ revision: record.revision, value: null });
  });

  it.each(kinds)('migrates legacy %s only after its transaction commits', async (kind) => {
    legacy.set(`ash.${kind}.s`, JSON.stringify(fixtures[kind]));
    let committed = false;
    observePut((store) => {
      store.transaction.addEventListener('complete', () => (committed = true));
    });
    const remove = vi.spyOn(localStorage, 'removeItem').mockImplementation((key) => {
      expect(committed).toBe(true);
      legacy.delete(key);
    });
    const record = await readRecovery(kind, 's');
    expect(record.value).toEqual(fixtures[kind]);
    expect(remove).toHaveBeenCalledWith(record.key);
    expect(await (await peer()).get('recovery', record.key)).toEqual({
      revision: record.revision,
      value: record.value,
    });
  });

  it.each(branchRequests)('migrates a legacy $action request with its exact parameters', async (request) => {
    const key = 'ash.branch.s';
    legacy.set(key, JSON.stringify(request));
    const recovered = await readRecovery('branch', 's');
    expect(recovered.value).toEqual(request);
    expect(await readRecovery('branch', 's')).toEqual(recovered);
    expect(legacy.has(key)).toBe(false);
  });

  it.each([
    { ...fixtures.branch, target: 'displayed-item' },
    {
      action: 'fork',
      target: 'turn',
      params: { ...branchBase, after_cursor: { kind: 'through_item', turn_id: 'turn' } },
    },
    { action: 'regenerate', target: 'turn', params: { ...branchBase, turn_id: 'turn' } },
    { action: 'select', target: 'displayed-branch', params: branchBase },
  ])('keeps an invalid persisted $action untouched rather than restoring it', async (value) => {
    const db = await peer();
    const key = 'ash.branch.s';
    const record = { revision: 'old-tab', value };
    await db.put('recovery', record, key);
    await expect(readRecovery('branch', 's')).rejects.toMatchObject({ kind: 'corrupt' });
    expect(await db.get('recovery', key)).toEqual(record);
  });

  it('never reads or deletes obsolete ash.draft keys', async () => {
    legacy.set('ash.draft.s', '{damaged old data');
    const get = vi.spyOn(localStorage, 'getItem');
    const remove = vi.spyOn(localStorage, 'removeItem');
    expect((await readRecovery('input', 's')).value).toBeNull();
    expect(get.mock.calls.every(([key]) => key === 'ash.input.s')).toBe(true);
    expect(remove).not.toHaveBeenCalled();
    expect(legacy.get('ash.draft.s')).toBe('{damaged old data');
  });

  it.each([false, true])(
    'does not overwrite an existing record during repeated migration (deleted=%s)',
    async (deleted) => {
      const record = await readRecovery('input', 's');
      await writeRecovery(record, deleted ? null : draft('新版'));
      legacy.set(record.key, JSON.stringify(draft('旧版')));
      expect(await readRecovery('input', 's')).toEqual(record);
      expect(legacy.has(record.key)).toBe(false);
    },
  );

  it.each(
    kinds.flatMap((kind) => [
      { kind, deleted: false },
      { kind, deleted: true },
    ]),
  )(
    'keeps current $kind authoritative over corrupt legacy data (deleted=$deleted)',
    async ({ kind, deleted }) => {
      const record = await readRecovery(kind, 's');
      await writeRecovery(record, deleted ? null : fixtures[kind]);
      const put = vi.spyOn(IDBObjectStore.prototype, 'put');
      for (const source of ['{broken JSON', JSON.stringify({ damaged: true })]) {
        legacy.set(record.key, source);
        expect(await readRecovery(kind, 's')).toEqual(record);
        expect(legacy.get(record.key)).toBe(source);
      }
      expect(recoveryEvents.onError).toHaveBeenCalledTimes(2);
      expect(recoveryEvents.onError).toHaveBeenCalledWith(expect.objectContaining({ kind: 'corrupt' }));
      expect(put).not.toHaveBeenCalled();
    },
  );

  it('does not replace corrupt current data with an otherwise valid legacy source', async () => {
    const db = await peer();
    await db.put('recovery', { revision: 'broken-current', value: {} }, 'ash.input.s');
    const source = JSON.stringify(draft('valid legacy'));
    legacy.set('ash.input.s', source);
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'corrupt' });
    expect(legacy.get('ash.input.s')).toBe(source);
    expect(await db.get('recovery', 'ash.input.s')).toEqual({ revision: 'broken-current', value: {} });
  });

  it('keeps a legacy value changed while migration was committing', async () => {
    const key = 'ash.input.s';
    const newer = JSON.stringify(draft('其他页面的新内容'));
    legacy.set(key, JSON.stringify(draft('原始内容')));
    observePut((store) => {
      store.transaction.addEventListener('complete', () => legacy.set(key, newer));
    });
    expect((await readRecovery('input', 's')).value).toEqual(draft('原始内容'));
    expect(legacy.get(key)).toBe(newer);
  });

  it('keeps the committed IDB record and reports failure when removing the legacy source fails', async () => {
    const key = 'ash.input.s';
    const source = JSON.stringify(draft());
    legacy.set(key, source);
    vi.spyOn(localStorage, 'removeItem').mockImplementation(() => {
      throw new DOMException('Storage denied', 'SecurityError');
    });
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'unavailable' });
    expect(legacy.get(key)).toBe(source);
    expect((await (await peer()).get('recovery', key)).value).toEqual(draft());
  });

  it('defaults only a missing mode to steer without changing submission identity or input', async () => {
    const { mode: _mode, ...old } = fixtures.uncertain;
    legacy.set('ash.uncertain.s', JSON.stringify(old));
    const record = await readRecovery('uncertain', 's');
    expect(record.value).toEqual({ ...old, mode: 'steer' });
    const db = await peer();
    expect((await db.get('recovery', record.key)).value).toEqual({ ...old, mode: 'steer' });
  });

  it.each(['followup', 'steer', 'inject'] as const)('preserves explicit submission mode %s', async (mode) => {
    legacy.set('ash.uncertain.s', JSON.stringify({ ...fixtures.uncertain, mode }));
    expect((await readRecovery('uncertain', 's')).value).toEqual({ ...fixtures.uncertain, mode });
  });

  it.each(kinds)('preserves corrupt legacy %s instead of treating it as missing', async (kind) => {
    const source = JSON.stringify({ id: 'broken', text: '不能丢弃' });
    legacy.set(`ash.${kind}.s`, source);
    await expect(readRecovery(kind, 's')).rejects.toMatchObject({ kind: 'corrupt' });
    expect(legacy.get(`ash.${kind}.s`)).toBe(source);
    expect(await (await peer()).get('recovery', `ash.${kind}.s`)).toBeUndefined();
  });

  it.each(['{broken', 'false', '[]'])('preserves malformed legacy JSON %s', async (source) => {
    legacy.set('ash.input.s', source);
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'corrupt' });
    expect(legacy.get('ash.input.s')).toBe(source);
  });

  it.each(kinds)('rejects a corrupt persisted %s value', async (kind) => {
    const db = await peer();
    await db.put('recovery', { revision: 'revision', value: {} }, `ash.${kind}.s`);
    await expect(readRecovery(kind, 's')).rejects.toMatchObject({ kind: 'corrupt' });
    expect(await db.get('recovery', `ash.${kind}.s`)).toEqual({ revision: 'revision', value: {} });
  });

  it('rejects malformed persisted envelopes and invalid submission modes', async () => {
    const db = await peer();
    await db.put('recovery', { value: draft() }, 'ash.input.s');
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'corrupt' });
    legacy.set('ash.uncertain.s', JSON.stringify({ ...fixtures.uncertain, mode: null }));
    await expect(readRecovery('uncertain', 's')).rejects.toMatchObject({ kind: 'corrupt' });
  });

  it('rejects request identities that do not match their storage target', async () => {
    for (const kind of ['create', 'copy', 'uncertain', 'branch'] as const) {
      legacy.set(`ash.${kind}.other`, JSON.stringify(fixtures[kind]));
      await expect(readRecovery(kind, 'other')).rejects.toMatchObject({ kind: 'corrupt' });
    }
  });

  it('saves and restores an 8 MiB Base64 snapshot without using localStorage for writes', async () => {
    const value: DraftInput = {
      text: '大图片',
      attachments: [{ kind: 'image', media_type: 'image/png', data: 'YWJj'.repeat((8 * 1024 * 1024) / 4) }],
    };
    const record = await readRecovery('input', 's');
    await writeRecovery(record, value);
    value.text = '修改调用者对象';
    expect(record.value?.text).toBe('大图片');
    await closeRecovery();
    expect((await readRecovery('input', 's')).value).toEqual({ ...value, text: '大图片' });
    expect(legacy.size).toBe(0);
  });
});

describe('atomic recovery changes', () => {
  it('publishes successful record values and revisions only after transaction completion', async () => {
    const first = await readRecovery('input', 'first');
    const second = await readRecovery('input', 'second');
    let completed = false;
    observePut((store) => {
      store.transaction.addEventListener('complete', () => {
        expect(first.revision).toBeNull();
        expect(first.value).toBeNull();
        expect(second.revision).toBeNull();
        completed = true;
      });
    });
    await commitRecovery([recoveryChange(first, draft('一')), recoveryChange(second, draft('二'))]);
    expect(completed).toBe(true);
    expect(first.value).toEqual(draft('一'));
    expect(second.value).toEqual(draft('二'));
    expect(first.revision).not.toBeNull();
    expect(second.revision).not.toBeNull();
  });

  it('detects competing records and never lets a stale save resurrect a deletion', async () => {
    const first = await readRecovery('input', 's');
    const stale = await readRecovery('input', 's');
    await writeRecovery(first, draft('保留'));
    await expect(writeRecovery(stale, draft('过期'))).rejects.toMatchObject({ kind: 'conflict' });
    expect(stale).toEqual({ key: 'ash.input.s', revision: null, value: null });
    const beforeDeletion = await readRecovery('input', 's');
    await writeRecovery(first, null);
    await expect(writeRecovery(beforeDeletion, draft('复活'))).rejects.toMatchObject({ kind: 'conflict' });
    expect(await readRecovery('input', 's')).toEqual(first);
  });

  it('does not let a stale branch retry or cleanup replace another tab’s request', async () => {
    const current = await readRecovery('branch', 's');
    await writeRecovery(current, fixtures.branch);
    const stale = await readRecovery('branch', 's');
    const replacement: BranchRequest = { action: 'select', target: branchBase.branch_id, params: branchBase };
    await writeRecovery(current, replacement);
    await expect(writeRecovery(stale, fixtures.branch)).rejects.toMatchObject({ kind: 'conflict' });
    await expect(writeRecovery(stale, null)).rejects.toMatchObject({ kind: 'conflict' });
    expect(await readRecovery('branch', 's')).toEqual(current);
  });

  it('allows only one of two simultaneous CAS writes to succeed', async () => {
    const first = await readRecovery('input', 's');
    const second = await readRecovery('input', 's');
    const results = await Promise.allSettled([
      writeRecovery(first, draft('一')),
      writeRecovery(second, draft('二')),
    ]);
    expect(results.map((result) => result.status).sort()).toEqual(['fulfilled', 'rejected']);
    const rejected = results.find((result) => result.status === 'rejected');
    expect(rejected).toMatchObject({ reason: { kind: 'conflict' } });
    expect((await readRecovery('input', 's')).value).toEqual(draft('一'));
  });

  it('detects writes made by another database connection', async () => {
    const record = await readRecovery('input', 's');
    const db = await peer();
    await db.put('recovery', { revision: 'other-tab', value: draft('其他标签页') }, record.key);
    await expect(writeRecovery(record, draft())).rejects.toMatchObject({ kind: 'conflict' });
    expect(record.revision).toBeNull();
    expect((await readRecovery('input', 's')).revision).toBe('other-tab');
  });

  it('atomically transfers input and clears a creation request', async () => {
    const source = await readRecovery('input', 's/');
    const destination = await readRecovery('input', 's/session');
    const creation = await readRecovery('create', 's');
    await commitRecovery([recoveryChange(source, draft()), recoveryChange(creation, fixtures.create)]);
    await commitRecovery([
      recoveryChange(source, null),
      recoveryChange(destination, source.value),
      recoveryChange(creation, null),
    ]);
    expect((await readRecovery('input', 's/')).value).toBeNull();
    expect((await readRecovery('input', 's/session')).value).toEqual(draft());
    expect((await readRecovery('create', 's')).value).toBeNull();
  });

  it('rolls back earlier puts when a later record conflicts', async () => {
    const first = await readRecovery('input', 'first');
    const second = await readRecovery('input', 'second');
    const current = await readRecovery('input', 'second');
    await writeRecovery(current, draft('其他标签页'));
    await expect(
      commitRecovery([recoveryChange(first, draft('不应提交')), recoveryChange(second, draft('冲突'))]),
    ).rejects.toMatchObject({ kind: 'conflict' });
    expect(first.revision).toBeNull();
    expect(first.value).toBeNull();
    expect(second.revision).toBeNull();
    expect((await readRecovery('input', 'first')).value).toBeNull();
    expect(await readRecovery('input', 'second')).toEqual(current);
  });

  it('rejects duplicate keys rather than publishing incompatible record revisions', async () => {
    const record = await readRecovery('input', 's');
    await expect(
      commitRecovery([recoveryChange(record, draft('一')), recoveryChange(record, draft('二'))]),
    ).rejects.toMatchObject({ kind: 'conflict' });
    expect(await readRecovery('input', 's')).toEqual(record);
  });

  it('rejects uncloneable proxies without modifying stored or in-memory records', async () => {
    const record = await readRecovery('input', 's');
    await writeRecovery(record, draft('已保存'));
    const previous = { ...record };
    await expect(writeRecovery(record, new Proxy(draft(), {}))).rejects.toMatchObject({
      kind: 'unavailable',
    });
    expect(record).toEqual(previous);
    expect(await readRecovery('input', 's')).toEqual(previous);
  });

  it('keeps memory unchanged and rolls back all writes when an actual transaction aborts', async () => {
    const first = await readRecovery('input', 'first');
    const second = await readRecovery('input', 'second');
    const put = observePut((store, request, key) => {
      if (key === second.key) request.addEventListener('success', () => store.transaction.abort());
    });
    await expect(
      commitRecovery([recoveryChange(first, draft()), recoveryChange(second, draft())]),
    ).rejects.toMatchObject({ kind: 'unavailable' });
    put.mockRestore();
    expect(first.revision).toBeNull();
    expect(second.revision).toBeNull();
    expect((await readRecovery('input', 'first')).value).toBeNull();
    expect((await readRecovery('input', 'second')).value).toBeNull();
  });

  it('retains the migration source on transaction abort and can retry', async () => {
    const source = JSON.stringify(draft());
    legacy.set('ash.input.s', source);
    const put = observePut((store, request) => {
      request.addEventListener('success', () => store.transaction.abort());
    });
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'unavailable' });
    put.mockRestore();
    expect(legacy.get('ash.input.s')).toBe(source);
    expect(await (await peer()).get('recovery', 'ash.input.s')).toBeUndefined();
    expect((await readRecovery('input', 's')).value).toEqual(draft());
    expect(legacy.has('ash.input.s')).toBe(false);
  });

  it('classifies quota failures and does not publish an unsuccessful write', async () => {
    const record = await readRecovery('input', 's');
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
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'unavailable' });
    expect((await readRecovery('input', 's')).value).toBeNull();
    expect(open).toHaveBeenCalledTimes(2);
  });

  it('reports blocked opening and closes the eventual connection rather than using it', async () => {
    const original = indexedDB.open.bind(indexedDB);
    const open = vi.spyOn(indexedDB, 'open').mockImplementationOnce((...args) => {
      const request = original(...args);
      queueMicrotask(() => request.dispatchEvent(new IDBVersionChangeEvent('blocked')));
      return request;
    });
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'upgrade' });
    expect(recoveryEvents.onError).toHaveBeenCalledWith(expect.any(RecoveryError));
    open.mockRestore();
    expect((await readRecovery('input', 's')).value).toBeNull();
  });

  it('closes on another connection upgrading and reports the lifecycle error', async () => {
    await readRecovery('input', 's');
    const upgraded = await openDB('ash-recovery', 2);
    peers.push(upgraded);
    expect(recoveryEvents.onError).toHaveBeenCalledWith(expect.objectContaining({ kind: 'upgrade' }));
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'upgrade' });
  });

  it('reports termination and refuses to pretend data was saved', async () => {
    const record = await readRecovery('input', 's');
    const db = await peer();
    // A real forced close raises the same unexpected-close event used by idb's terminated callback.
    // Capture the module connection while opening it, rather than merely terminating the peer.
    await closeRecovery();
    const original = indexedDB.open.bind(indexedDB);
    let moduleConnection: IDBDatabase | undefined;
    vi.spyOn(indexedDB, 'open').mockImplementationOnce((...args) => {
      const request = original(...args);
      request.addEventListener('success', () => (moduleConnection = request.result));
      return request;
    });
    await readRecovery('input', 's');
    expect(moduleConnection).toBeDefined();
    // fake-indexeddb 6.2.8 incorrectly declares a constructor parameter; runtime expects an instance.
    forceCloseDatabase(moduleConnection as unknown as Parameters<typeof forceCloseDatabase>[0]);
    await expect(writeRecovery(record, draft())).rejects.toMatchObject({ kind: 'upgrade' });
    expect(recoveryEvents.onError).toHaveBeenCalledWith(expect.objectContaining({ kind: 'upgrade' }));
    expect(await db.get('recovery', record.key)).toBeUndefined();
  });
});
