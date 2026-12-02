import 'fake-indexeddb/auto';
import { IDBFactory, IDBObjectStore, IDBVersionChangeEvent, forceCloseDatabase } from 'fake-indexeddb';
import { openDB, type IDBPDatabase } from 'idb';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import type { BranchRequest, DraftInput, RecoveryKind, RecoveryValues } from './recovery';

let readRecovery: typeof import('./recovery').readRecovery;
let writeRecovery: typeof import('./recovery').writeRecovery;
let commitRecovery: typeof import('./recovery').commitRecovery;
let recoveryChange: typeof import('./recovery').recoveryChange;
let recoveryEvents: typeof import('./recovery').recoveryEvents;
let RecoveryError: typeof import('./recovery').RecoveryError;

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
  create: {
    project_id: 's',
    session_id: 'new-session',
    model: 'provider/model',
    input_item_id: 'first',
    input: { content: [] },
  },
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
let peers: IDBPDatabase[];

beforeEach(async () => {
  vi.resetModules();
  ({ readRecovery, writeRecovery, commitRecovery, recoveryChange, recoveryEvents, RecoveryError } =
    await import('./recovery'));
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
    const record = await readRecovery('input', 'http-origin');
    await writeRecovery(record, draft('局域网草稿'));
    expect(record.revision).toMatch(/^[0-9a-f-]{36}$/);
    expect((await readRecovery('input', 'http-origin')).value).toEqual(draft('局域网草稿'));
  });
  it('shares one lazy connection for simultaneous reads', async () => {
    const open = vi.spyOn(indexedDB, 'open');
    expect(open).not.toHaveBeenCalled();
    const [first, second] = await Promise.all([readRecovery('input', 's'), readRecovery('input', 's')]);
    expect(open).toHaveBeenCalledTimes(1);
    expect(first).toEqual({ key: 'ash.input.s', revision: null, value: null });
    expect(second).toEqual(first);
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

  it.each(branchRequests)(
    'restores a persisted $action request with its exact parameters',
    async (request) => {
      const record = await readRecovery('branch', 's');
      await writeRecovery(record, request);
      expect(await readRecovery('branch', 's')).toEqual({ ...record, value: request });
    },
  );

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

  it.each(['followup', 'steer', 'inject'] as const)('preserves explicit submission mode %s', async (mode) => {
    const record = await readRecovery('uncertain', 's');
    const value = { ...fixtures.uncertain, mode };
    await writeRecovery(record, value);
    expect((await readRecovery('uncertain', 's')).value).toEqual(value);
  });

  it.each(kinds)('rejects a corrupt persisted %s value', async (kind) => {
    const db = await peer();
    await db.put('recovery', { revision: 'revision', value: {} }, `ash.${kind}.s`);
    await expect(readRecovery(kind, 's')).rejects.toMatchObject({ kind: 'corrupt' });
    expect(await db.get('recovery', `ash.${kind}.s`)).toEqual({ revision: 'revision', value: {} });
  });

  it('rejects ACP-bound drafts and creation requests without deleting them', async () => {
    const db = await peer();
    for (const [kind, value] of [
      ['input', { ...draft(), engine_id: 'external', model: 'provider/model' }],
      ['create', { ...fixtures.create, engine_id: 'external' }],
      ['create', { project_id: 's', session_id: 'new-session', engine_id: 'external' }],
    ] as const) {
      const key = `ash.${kind}.s`;
      const record = { revision: 'revision', value };
      await db.put('recovery', record, key);
      await expect(readRecovery(kind, 's')).rejects.toMatchObject({ kind: 'corrupt' });
      expect(await db.get('recovery', key)).toEqual(record);
    }
  });

  it('retains an unsupported pre-start creation for manual reconciliation', async () => {
    const db = await peer();
    const record = {
      revision: 'legacy',
      value: { project_id: 's', session_id: 'old', model: 'provider/model' },
    };
    await db.put('recovery', record, 'ash.create.s');
    await expect(readRecovery('create', 's')).rejects.toMatchObject({ kind: 'unsupported' });
    expect(await db.get('recovery', 'ash.create.s')).toEqual(record);
  });

  it.each([
    ['input', { ...draft(), unexpected: true }],
    ['create', { ...fixtures.create, unexpected: true }],
    ['create', { ...fixtures.create, input_item_id: 'item', input: { content: [] }, unexpected: true }],
  ] as const)('leaves a %s record with unknown keys untouched', async (kind, value) => {
    const db = await peer();
    const key = `ash.${kind}.s`;
    const record = { revision: 'revision', value };
    await db.put('recovery', record, key);
    await expect(readRecovery(kind, 's')).rejects.toMatchObject({ kind: 'corrupt' });
    expect(await db.get('recovery', key)).toEqual(record);
  });

  it('writes current draft, create and start records with their supported fields', async () => {
    const input = await readRecovery('input', 's');
    const create = await readRecovery('create', 's');
    const value: DraftInput = {
      text: 'draft',
      attachments: [{ kind: 'file', name: 'a', text: 'b' }],
      model: 'provider/model',
    };
    await writeRecovery(input, value);
    expect((await readRecovery('input', 's')).value).toEqual(value);
    await writeRecovery(create, fixtures.create);
    expect((await readRecovery('create', 's')).value).toEqual(fixtures.create);
    const start = {
      ...fixtures.create,
      input_item_id: 'item',
      input: { content: [{ kind: 'text' as const, text: 'hello' }] },
    };
    await writeRecovery(create, start);
    expect((await readRecovery('create', 's')).value).toEqual(start);
  });

  it('rejects malformed persisted envelopes and invalid submission modes', async () => {
    const db = await peer();
    await db.put('recovery', { value: draft() }, 'ash.input.s');
    await expect(readRecovery('input', 's')).rejects.toMatchObject({ kind: 'corrupt' });
    for (const mode of [undefined, null]) {
      const key = 'ash.uncertain.s';
      const record = { revision: 'revision', value: { ...fixtures.uncertain, mode } };
      await db.put('recovery', record, key);
      await expect(readRecovery('uncertain', 's')).rejects.toMatchObject({ kind: 'corrupt' });
      expect(await db.get('recovery', key)).toEqual(record);
    }
  });

  it('rejects request identities that do not match their storage target', async () => {
    const db = await peer();
    for (const kind of ['create', 'copy', 'uncertain', 'branch'] as const) {
      await db.put('recovery', { revision: 'revision', value: fixtures[kind] }, `ash.${kind}.other`);
      await expect(readRecovery(kind, 'other')).rejects.toMatchObject({ kind: 'corrupt' });
    }
  });

  it('saves and restores an 8 MiB Base64 snapshot', async () => {
    const value: DraftInput = {
      text: '大图片',
      attachments: [{ kind: 'image', media_type: 'image/png', data: 'YWJj'.repeat((8 * 1024 * 1024) / 4) }],
    };
    const record = await readRecovery('input', 's');
    await writeRecovery(record, value);
    value.text = '修改调用者对象';
    expect(record.value?.text).toBe('大图片');
    vi.resetModules();
    const reloaded = await import('./recovery');
    expect((await reloaded.readRecovery('input', 's')).value).toEqual({ ...value, text: '大图片' });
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
    // Capture the module's first connection; terminating a peer would not exercise its callback.
    const original = indexedDB.open.bind(indexedDB);
    let moduleConnection: IDBDatabase | undefined;
    vi.spyOn(indexedDB, 'open').mockImplementationOnce((...args) => {
      const request = original(...args);
      request.addEventListener('success', () => (moduleConnection = request.result));
      return request;
    });
    const record = await readRecovery('input', 's');
    const db = await peer();
    expect(moduleConnection).toBeDefined();
    const terminated = new Promise<Error>((resolve) => {
      recoveryEvents.onError = resolve;
    });
    // fake-indexeddb 6.2.8 incorrectly declares a constructor parameter; runtime expects an instance.
    forceCloseDatabase(moduleConnection as unknown as Parameters<typeof forceCloseDatabase>[0]);
    await expect(terminated).resolves.toMatchObject({ kind: 'upgrade' });
    await expect(writeRecovery(record, draft())).rejects.toMatchObject({ kind: 'upgrade' });
    expect(await db.get('recovery', record.key)).toBeUndefined();
  });
});
