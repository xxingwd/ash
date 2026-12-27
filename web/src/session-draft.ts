import { createSignal } from 'solid-js';
import { composerFromInput, messageInput } from './composer-input';
import { RpcError, type RpcClient } from './rpc-client';
import { followup, firstMessage, submitMessage } from './session-submission';
import type { Input } from './protocol';
import type { InputWithdrawal } from './session-wire';
import { readRecovery, writeRecovery, type DraftInput } from './recovery';

// Mirrors the App's per-input admission limits; the server remains authoritative.
export const maxInputBytes = 8 * 1024 * 1024;
export const maxInputParts = 64;
const utf8 = new TextEncoder();

export function inputError(input: Input): string | undefined {
  if (input.content.length > maxInputParts) return '一条消息最多包含 64 个文字或附件部分。';
  const bytes = input.content.reduce((total, part) => {
    if (part.kind === 'text') return total + utf8.encode(part.text).length;
    const padding = part.data.endsWith('==') ? 2 : part.data.endsWith('=') ? 1 : 0;
    return total + utf8.encode(part.media_type).length + Math.floor((part.data.length * 3) / 4) - padding;
  }, 0);
  if (bytes > maxInputBytes) return '文字和附件合计不能超过 8 MiB。';
}

export const draftPayload = (draft: DraftInput) =>
  draft.original ?? messageInput(draft.text, draft.attachments);
const hasContent = (draft: DraftInput) => !!draft.text || !!draft.attachments.length || !!draft.original;
export const canRestoreInput = (draft: DraftInput) => !hasContent(draft) && !draft.pending && !draft.edit;

export function restoreInput(draft: DraftInput, receipt: InputWithdrawal): DraftInput {
  const { message, attachments } = composerFromInput(receipt.input);
  return {
    ...draft,
    text: [message, draft.text].filter(Boolean).join('\n\n'),
    attachments: [...attachments, ...draft.attachments],
    original: canRestoreInput(draft) ? receipt.input : undefined,
    mode: receipt.mode,
    withdrawal: undefined,
  };
}

export function createDraft(key: string) {
  const [input, setInput] = createSignal<DraftInput>({ text: '', attachments: [], mode: 'followup' });
  const [ready, setReady] = createSignal(false);
  const [withdrawing, setWithdrawing] = createSignal(false);
  const [sending, setSending] = createSignal(false);
  const [storageError, setStorageError] = createSignal('');
  const [sendError, setSendError] = createSignal('');
  const record = readRecovery('flatDraft', key);
  void record.then(
    ({ value }) => {
      if (value) setInput(value);
      setReady(true);
    },
    (error: Error) => setStorageError(error.message),
  );
  let writes = Promise.resolve();
  let retired = false;
  async function save(value: DraftInput, afterCommit = false) {
    if (retired) return false;
    if (value.edit && !hasContent(value)) {
      value = { ...value, edit: undefined };
      setSendError('');
    }
    if (!afterCommit) setInput(value);
    const next = writes
      .catch(() => {})
      .then(async () => {
        const owner = await record;
        const empty =
          canRestoreInput(value) &&
          !value.model &&
          !value.child_model &&
          value.mode === 'followup' &&
          !value.withdrawal &&
          (!value.git_branch || value.git_branch.kind === 'current');
        if (!empty || owner.value !== null) await writeRecovery(owner, empty ? null : value);
      });
    writes = next;
    try {
      await next;
      if (afterCommit) setInput(value);
      if (writes === next) setStorageError('');
      return true;
    } catch (error) {
      if (writes === next) setStorageError(error instanceof Error ? error.message : String(error));
      return false;
    }
  }
  async function submit(
    rpc: RpcClient,
    target: { session: string; branch: string } | { project: string; model: string },
    writable: () => boolean,
  ) {
    const draft = input();
    const epoch = rpc.identity();
    let pending = draft.pending;
    if (!pending) {
      const payload = draftPayload(draft);
      const error = inputError(payload);
      if (error) {
        setSendError(error);
        return;
      }
      if ('session' in target) {
        const request = followup(target.branch, payload, draft.edit);
        pending = { session: target.session, item: request.input_item_id, request };
      } else {
        const request = firstMessage(target.project, target.model, payload, draft);
        pending = { session: request.session_id, item: request.input_item_id, request };
      }
    }
    const { request } = pending;
    const saved = {
      ...draft,
      edit: undefined,
      model: request.kind === 'start' ? request.model : draft.model,
      pending,
    };
    setSending(true);
    setSendError('');
    try {
      if (!(await save(saved))) return;
      if (rpc.identity() !== epoch || !writable()) {
        setSendError('连接或会话已更换，请确认上次发送。');
        return;
      }
      const started = await submitMessage(rpc, request);
      if (
        await save(
          { text: '', attachments: [], mode: 'followup', model: saved.model, withdrawal: saved.withdrawal },
          true,
        )
      )
        return started;
    } catch (error) {
      if (error instanceof RpcError && error.kind !== 'OutcomeUnknown') {
        const edit =
          request.kind === 'fork'
            ? { anchor_item_id: request.anchor_item_id, expected_head: request.expected_head }
            : undefined;
        await save({ ...saved, pending: undefined, edit }, true);
      }
      setSendError(error instanceof Error ? error.message : String(error));
    } finally {
      setSending(false);
    }
  }
  return {
    submit,
    retire: async () => {
      retired = true;
      await writes.catch(() => {});
    },
    input,
    ready,
    save,
    withdrawing,
    setWithdrawing,
    sending,
    storageError,
    sendError,
    setSendError,
    inputReading: new Map<string, { top: number }>(),
    transcriptReading: {
      top: 0,
      following: true,
      anchor: undefined as { item: string; offset: number } | undefined,
    },
  };
}

// Keep one in-memory draft per session. A replaced branch can still finish
// recording its submission result under its original IndexedDB key.
export function draftCache() {
  const drafts = new Map<string, { key: string; draft: ReturnType<typeof createDraft> }>();
  return {
    open(key: string, session?: string) {
      const slot = session ?? key;
      const current = drafts.get(slot);
      if (current?.key === key) return current.draft;
      const draft = createDraft(key);
      drafts.set(slot, { key, draft });
      return draft;
    },
    async remove(session: string) {
      const current = drafts.get(session);
      drafts.delete(session);
      return current?.draft.retire();
    },
  };
}
