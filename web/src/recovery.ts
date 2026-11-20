import { openDB, type DBSchema, type IDBPDatabase } from 'idb';
import { v4 as newId } from 'uuid';
import type { ComposerAttachment } from './composer-input';
import type { Input, InputMode, TurnCursor } from './protocol';

export type DraftInput = { text: string; attachments: ComposerAttachment[]; model?: string };
export type CreateRequest = { session_id: string; project_id: string; model: string };
type CopyRequest = { source_session_id: string; session_id: string };
type BranchParams = { branch_id: string; session_id: string; expected_revision: string };
export type BranchRequest = { target: string } & (
  | { action: 'fork'; params: BranchParams & { after_cursor: TurnCursor } }
  | { action: 'edit'; params: BranchParams & { item_id: string } }
  | { action: 'regenerate'; params: BranchParams & { turn_id: string; input_item_id: string } }
  | { action: 'select'; params: BranchParams }
);
export type BranchAction = BranchRequest['action'];
export type Submission = {
  id: string;
  session: string;
  branch: string;
  text: string;
  input: Input;
  mode: InputMode;
};
export type RecoveryValues = {
  input: DraftInput;
  uncertain: Submission;
  create: CreateRequest;
  copy: CopyRequest;
  branch: BranchRequest;
};
export type RecoveryKind = keyof RecoveryValues;
export type RecoveryRecord<K extends RecoveryKind> = {
  key: string;
  revision: string | null;
  value: RecoveryValues[K] | null;
};
type RecoveryChange<K extends RecoveryKind = RecoveryKind> = {
  [P in K]: { record: RecoveryRecord<P>; value: RecoveryValues[P] | null };
}[K];
type RecoveryErrorKind = 'quota' | 'unavailable' | 'corrupt' | 'conflict' | 'upgrade';

const messages: Record<RecoveryErrorKind, string> = {
  quota: '本地存储空间不足，请释放空间后重试；当前内容仍保留在内存中。',
  unavailable: '本地恢复存储不可用，操作未完成；请保留当前页面并检查浏览器存储权限。',
  corrupt: '本地恢复数据损坏，已保留原数据；请勿重复提交操作。',
  conflict: '其他页面已更新此恢复记录；当前内容仍保留在内存中，请先复制未保存内容，再刷新核对。',
  upgrade: '本地恢复存储连接已阻塞、升级或中断；请关闭其他旧页面后刷新。',
};
export class RecoveryError extends Error {
  constructor(
    public readonly kind: RecoveryErrorKind,
    options?: ErrorOptions,
  ) {
    super(messages[kind], options);
    this.name = 'RecoveryError';
  }
}

/** Lifecycle failures have no pending caller; the controller owns their presentation. */
export const recoveryEvents: { onError: (error: Error) => void } = { onError: () => {} };

type StoredRecord = { revision: string; value: RecoveryValues[RecoveryKind] | null };
interface RecoveryDatabase extends DBSchema {
  recovery: { key: string; value: StoredRecord };
}
let connection: Promise<IDBPDatabase<RecoveryDatabase>> | null = null;
let lifecycleError: RecoveryError | null = null;

function storageError(error: unknown): RecoveryError {
  if (error instanceof RecoveryError) return error;
  const name = error instanceof Error ? error.name : '';
  return new RecoveryError(
    name === 'QuotaExceededError' ? 'quota' : name === 'VersionError' ? 'upgrade' : 'unavailable',
    { cause: error },
  );
}

function database(): Promise<IDBPDatabase<RecoveryDatabase>> {
  if (lifecycleError) return Promise.reject(lifecycleError);
  if (connection) return connection;
  const opening = new Promise<IDBPDatabase<RecoveryDatabase>>((resolve, reject) => {
    let failed = false;
    let opened: IDBPDatabase<RecoveryDatabase> | undefined;
    const fail = (persistent: boolean) => {
      failed = true;
      const error = new RecoveryError('upgrade');
      if (persistent) lifecycleError = error;
      opened?.close();
      reject(error);
      recoveryEvents.onError(error);
    };
    void openDB<RecoveryDatabase>('ash-recovery', 1, {
      upgrade(db) {
        db.createObjectStore('recovery');
      },
      blocked() {
        fail(false);
      },
      blocking() {
        fail(true);
      },
      terminated() {
        fail(true);
      },
    }).then(
      (db) => {
        opened = db;
        if (failed) db.close();
        else resolve(db);
      },
      (error: unknown) => reject(storageError(error)),
    );
  });
  connection = opening;
  void opening.catch(() => {
    if (connection === opening) connection = null;
  });
  return opening;
}

/** Closes only this module's connection. Stored data and database version are untouched. */
export async function closeRecovery(): Promise<void> {
  const current = connection;
  connection = null;
  lifecycleError = null;
  if (current) {
    try {
      (await current).close();
    } catch {
      // An unsuccessful opening owns no connection to close.
    }
  }
}

function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && Object.getPrototypeOf(value) === Object.prototype;
}
function strings(value: Record<string, unknown>, keys: string[]): boolean {
  return keys.every((key) => typeof value[key] === 'string');
}
function attachment(value: unknown): boolean {
  return (
    object(value) &&
    ((value.kind === 'image' && strings(value, ['media_type', 'data'])) ||
      (value.kind === 'file' && strings(value, ['name', 'text'])))
  );
}
function input(value: unknown): boolean {
  return (
    object(value) &&
    Array.isArray(value.content) &&
    value.content.every(
      (part: unknown) =>
        object(part) &&
        ((part.kind === 'text' && typeof part.text === 'string') ||
          (part.kind === 'image' && strings(part, ['media_type', 'data']))),
    )
  );
}

function branchRequest(value: Record<string, unknown>, sessionId: string): value is BranchRequest {
  const { target, params } = value;
  if (
    typeof target !== 'string' ||
    !object(params) ||
    params.session_id !== sessionId ||
    !strings(params, ['branch_id', 'expected_revision'])
  )
    return false;
  switch (value.action) {
    case 'fork': {
      const cursor = params.after_cursor;
      return (
        object(cursor) &&
        cursor.turn_id === target &&
        (cursor.kind === 'end_of_turn' ||
          (cursor.kind === 'through_item' && typeof cursor.item_id === 'string'))
      );
    }
    case 'edit':
      return params.item_id === target;
    case 'regenerate':
      return params.turn_id === target && typeof params.input_item_id === 'string';
    case 'select':
      return params.branch_id === target;
    default:
      return false;
  }
}

/** Validation is at the persistence boundary, not a fallback to an empty draft. */
function normalize<K extends RecoveryKind>(
  kind: K,
  target: string,
  value: unknown,
): RecoveryValues[K] | null {
  if (value === null) return null;
  if (!object(value)) throw new RecoveryError('corrupt');
  let valid = false;
  switch (kind) {
    case 'input':
      valid =
        typeof value.text === 'string' &&
        (value.model === undefined || typeof value.model === 'string') &&
        Array.isArray(value.attachments) &&
        value.attachments.every(attachment);
      break;
    case 'uncertain':
      valid =
        strings(value, ['id', 'session', 'branch', 'text']) &&
        value.session === target &&
        input(value.input) &&
        (value.mode === undefined || ['followup', 'steer', 'inject'].includes(value.mode as string));
      if (valid && value.mode === undefined) value = { ...value, mode: 'steer' };
      break;
    case 'create':
      valid = strings(value, ['session_id', 'project_id', 'model']) && value.project_id === target;
      break;
    case 'copy':
      valid = strings(value, ['source_session_id', 'session_id']) && value.source_session_id === target;
      break;
    case 'branch':
      valid = branchRequest(value, target);
      break;
  }
  if (!valid) throw new RecoveryError('corrupt');
  return value as RecoveryValues[K];
}

function identity(key: string): { kind: RecoveryKind; target: string } {
  const match = /^ash\.(input|uncertain|create|copy|branch)\.(.*)$/.exec(key);
  if (!match) throw new RecoveryError('corrupt');
  return { kind: match[1] as RecoveryKind, target: match[2]! };
}
function stored<K extends RecoveryKind>(kind: K, target: string, value: unknown): RecoveryRecord<K> {
  const key = `ash.${kind}.${target}`;
  if (value === undefined) return { key, revision: null, value: null };
  if (!object(value) || typeof value.revision !== 'string' || !value.revision)
    throw new RecoveryError('corrupt');
  return { key, revision: value.revision, value: normalize(kind, target, value.value) };
}

export async function readRecovery<K extends RecoveryKind>(
  kind: K,
  target: string,
): Promise<RecoveryRecord<K>> {
  try {
    const db = await database();
    const key = `ash.${kind}.${target}`;
    const source = localStorage.getItem(key);
    const tx = db.transaction('recovery', 'readwrite');
    try {
      let result = stored(kind, target, await tx.store.get(key));
      let legacy: RecoveryValues[K] | null = null;
      let damagedSource: RecoveryError | null = null;
      if (source !== null) {
        try {
          legacy = normalize(kind, target, JSON.parse(source));
        } catch (error) {
          const corruption =
            error instanceof RecoveryError ? error : new RecoveryError('corrupt', { cause: error });
          if (result.revision === null) throw corruption;
          // A stale legacy source cannot hide an authoritative current record or tombstone.
          damagedSource = corruption;
        }
      }
      if (result.revision === null && source !== null) {
        result = { key, revision: newId(), value: legacy };
        await tx.store.put({ revision: result.revision!, value: result.value }, key);
      }
      await tx.done;
      if (damagedSource) recoveryEvents.onError(damagedSource);
      else if (source !== null && localStorage.getItem(key) === source) localStorage.removeItem(key);
      return result;
    } catch (error) {
      // Observe transaction completion even when get/put throws synchronously (e.g. DataCloneError).
      try {
        tx.abort();
      } catch {
        // The transaction may already have committed or aborted.
      }
      await tx.done.catch(() => {});
      throw error;
    }
  } catch (error) {
    if (error instanceof SyntaxError) throw new RecoveryError('corrupt', { cause: error });
    throw storageError(error);
  }
}

export function recoveryChange<K extends RecoveryKind>(
  record: RecoveryRecord<K>,
  value: RecoveryValues[K] | null,
): RecoveryChange<K> {
  return { record, value } as RecoveryChange<K>;
}

export async function writeRecovery<K extends RecoveryKind>(
  record: RecoveryRecord<K>,
  value: RecoveryValues[K] | null,
): Promise<void> {
  // Erase the generic only after the factory has checked the record/value pair.
  await commitRecovery([recoveryChange(record, value) as RecoveryChange]);
}

/** Compare-and-swap all records in one real IDB transaction; publish revisions only after tx.done. */
export async function commitRecovery(changes: RecoveryChange[]): Promise<void> {
  if (!changes.length) return;
  try {
    // structuredClone rejects proxies/functions and detaches the persisted snapshot from caller mutation.
    const snapshots = changes.map(({ record, value }) => {
      const { kind, target } = identity(record.key);
      return {
        record,
        kind,
        target,
        value: normalize(kind, target, structuredClone(value)),
        revision: newId(),
      };
    });
    if (new Set(snapshots.map(({ record }) => record.key)).size !== snapshots.length)
      throw new RecoveryError('conflict');
    const db = await database();
    const tx = db.transaction('recovery', 'readwrite');
    try {
      for (const change of snapshots) {
        const current = stored(change.kind, change.target, await tx.store.get(change.record.key));
        if (current.revision !== change.record.revision) throw new RecoveryError('conflict');
        await tx.store.put({ revision: change.revision, value: change.value }, change.record.key);
      }
      await tx.done;
    } catch (error) {
      try {
        tx.abort();
      } catch {
        // An IDB failure may already have aborted the transaction.
      }
      await tx.done.catch(() => {});
      throw error;
    }
    for (const change of snapshots) {
      change.record.revision = change.revision;
      change.record.value = change.value;
    }
  } catch (error) {
    throw storageError(error);
  }
}
