import { openDB, type DBSchema, type IDBPDatabase } from 'idb';
import { v4 as newId } from 'uuid';
import type { ComposerAttachment } from './composer-input';
import type { InputWithdrawal } from './session-wire';
import { isGitBranch, type GitBranch } from './git-branch';
import type { Input, InputMode } from './protocol';

export type Edit = { anchor_item_id: string; expected_head: string };
export type StartOptions = { git_branch?: GitBranch; child_model?: string };
export type PendingRequest =
  | ({ kind: 'fork'; branch_id: string; input_item_id: string; input: Input } & Edit)
  | { kind: 'send'; branch_id: string; input_item_id: string; input: Input; mode: InputMode }
  | (StartOptions & {
      kind: 'start';
      session_id: string;
      project_id: string;
      model: string;
      input_item_id: string;
      input: Input;
    });

export type DraftInput = StartOptions & {
  text: string;
  attachments: ComposerAttachment[];
  model?: string;
  mode: InputMode;
  original?: Input;
  edit?: Edit;
  withdrawal?: { item: string; receipt?: InputWithdrawal };
  pending?: { item: string; session: string; request: PendingRequest };
};
export type RecoveryValues = {
  flatDraft: DraftInput;
  copy: { source_session_id: string; session_id: string; anchor_item_id?: string };
};
export type RecoveryKind = keyof RecoveryValues;
type RecoveryRecord<K extends RecoveryKind> = {
  readonly kind: K;
  readonly target: string;
  revision: string | null;
  value: RecoveryValues[K] | null;
};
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
const inputMode = (value: unknown): value is InputMode =>
  value === 'followup' || value === 'steer' || value === 'inject';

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

function knownKeys(value: Record<string, unknown>, keys: string[]): boolean {
  return Object.keys(value).every((key) => keys.includes(key));
}

function validStartOptions(value: Record<string, unknown>): boolean {
  return (
    (value.git_branch === undefined || isGitBranch(value.git_branch)) &&
    (value.child_model === undefined || (typeof value.child_model === 'string' && !!value.child_model.trim()))
  );
}

function isInputRequest(value: unknown): value is PendingRequest {
  if (!object(value) || typeof value.kind !== 'string') return false;
  if (value.kind === 'fork') {
    return (
      knownKeys(value, ['kind', 'branch_id', 'input_item_id', 'input', 'anchor_item_id', 'expected_head']) &&
      strings(value, ['branch_id', 'input_item_id', 'anchor_item_id', 'expected_head']) &&
      input(value.input)
    );
  }
  if (value.kind === 'send') {
    return (
      knownKeys(value, ['kind', 'branch_id', 'input_item_id', 'input', 'mode']) &&
      strings(value, ['branch_id', 'input_item_id']) &&
      input(value.input) &&
      inputMode(value.mode)
    );
  }
  if (value.kind === 'start') {
    return (
      knownKeys(value, [
        'kind',
        'session_id',
        'project_id',
        'model',
        'input_item_id',
        'input',
        'git_branch',
        'child_model',
      ]) &&
      strings(value, ['session_id', 'project_id', 'model', 'input_item_id']) &&
      input(value.input) &&
      validStartOptions(value)
    );
  }
  return false;
}

function pendingRequest(target: string, pending: unknown): boolean {
  if (
    !object(pending) ||
    typeof pending.session !== 'string' ||
    !knownKeys(pending, ['item', 'session', 'request'])
  )
    return false;
  const { request } = pending;
  if (!isInputRequest(request) || request.input_item_id !== pending.item) return false;
  return request.kind !== 'start'
    ? target === `branch:${pending.session}:${request.branch_id}`
    : request.session_id === pending.session && target === `project:${request.project_id}`;
}

function withdrawal(value: unknown): boolean {
  if (!object(value) || typeof value.item !== 'string') return false;
  const { receipt } = value;
  return receipt === undefined || (object(receipt) && input(receipt.input) && inputMode(receipt.mode));
}

/** Validation is at the persistence boundary, not a fallback to an empty draft. */
function validateValue<K extends RecoveryKind>(
  kind: K,
  target: string,
  value: unknown,
): RecoveryValues[K] | null {
  if (value === null) return null;
  if (!object(value)) throw new RecoveryError('corrupt');
  let valid = false;
  switch (kind) {
    case 'flatDraft':
      valid =
        typeof value.text === 'string' &&
        (value.model === undefined || typeof value.model === 'string') &&
        Array.isArray(value.attachments) &&
        value.attachments.every(attachment) &&
        knownKeys(value, [
          'text',
          'attachments',
          'model',
          'git_branch',
          'child_model',
          'mode',
          'pending',
          'original',
          'withdrawal',
          'edit',
        ]) &&
        (value.edit === undefined ||
          (object(value.edit) && strings(value.edit, ['anchor_item_id', 'expected_head']))) &&
        inputMode(value.mode) &&
        validStartOptions(value) &&
        (value.original === undefined || input(value.original)) &&
        (value.withdrawal === undefined || withdrawal(value.withdrawal)) &&
        (value.pending === undefined || pendingRequest(target, value.pending));
      break;
    case 'copy':
      valid =
        strings(value, ['source_session_id', 'session_id']) &&
        (value.anchor_item_id === undefined
          ? value.source_session_id === target
          : typeof value.anchor_item_id === 'string' &&
            typeof value.source_session_id === 'string' &&
            target === `${value.source_session_id}:${value.anchor_item_id}`);
      break;
  }
  if (!valid) throw new RecoveryError('corrupt');
  return value as RecoveryValues[K];
}

export async function readRecovery<K extends RecoveryKind>(
  kind: K,
  target: string,
): Promise<RecoveryRecord<K>> {
  try {
    const db = await database();
    const value = await db.get('recovery', `ash.${kind}.${target}`);
    if (value === undefined) return { kind, target, revision: null, value: null };
    if (!object(value) || typeof value.revision !== 'string' || !value.revision)
      throw new RecoveryError('corrupt');
    return { kind, target, revision: value.revision, value: validateValue(kind, target, value.value) };
  } catch (error) {
    throw storageError(error);
  }
}

export async function writeRecovery<K extends RecoveryKind>(
  record: RecoveryRecord<K>,
  value: RecoveryValues[K] | null,
): Promise<void> {
  try {
    const { kind, target, revision } = record;
    const key = `ash.${kind}.${target}`;
    const snapshot = { revision: newId(), value: validateValue(kind, target, structuredClone(value)) };
    const db = await database();
    const tx = db.transaction('recovery', 'readwrite');
    try {
      const current = await tx.store.get(key);
      if ((current === undefined ? null : current.revision) !== revision) throw new RecoveryError('conflict');
      await tx.store.put(snapshot, key);
      await tx.done;
    } catch (error) {
      await tx.done.catch(() => {});
      throw error;
    }
    Object.assign(record, snapshot);
  } catch (error) {
    throw storageError(error);
  }
}

/** Only call for IDs whose permanent deletion has been confirmed by the server. */
export async function forgetDeletedSessionRecovery(ids: readonly string[]) {
  if (!ids.length) return;
  try {
    const db = await database();
    const tx = db.transaction('recovery', 'readwrite');
    const keys = await tx.store.getAllKeys();
    for (const key of keys) {
      if (
        ids.some(
          (id) =>
            key.startsWith(`ash.flatDraft.branch:${id}:`) ||
            key === `ash.copy.${id}` ||
            key.startsWith(`ash.copy.${id}:`),
        )
      )
        await tx.store.put({ revision: newId(), value: null }, key);
    }
    await tx.done;
  } catch (error) {
    throw storageError(error);
  }
}
