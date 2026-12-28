import { v4 as newId } from 'uuid';
import type { Input } from './protocol';
import type { RpcClient } from './rpc-client';
import type { SessionState } from './session-wire';
import { restoreInput, type createDraft } from './session-draft';
import { readRecovery, writeRecovery } from './recovery';

export type SessionMutationRpc = {
  call(method: 'session/copy' | 'session/setArchived', params: object): Promise<null>;
};

export function sharedWorktreeNotice(branch: string) {
  return `新会话将与原会话共用工作树「${branch}」，双方都会看到未提交的文件改动。`;
}

export async function copySession(
  rpc: SessionMutationRpc,
  source_session_id: string,
  current: () => boolean,
  anchor_item_id?: string,
): Promise<string | undefined> {
  const record = await readRecovery(
    'copy',
    anchor_item_id ? `${source_session_id}:${anchor_item_id}` : source_session_id,
  );
  if (!current()) return;
  const request = record.value ?? {
    source_session_id,
    session_id: newId(),
    ...(anchor_item_id ? { anchor_item_id } : {}),
  };
  if (!record.value) await writeRecovery(record, request);
  if (!current()) return;
  await rpc.call('session/copy', request);
  await writeRecovery(record, null);
  return request.session_id;
}

export function setSessionArchived(
  rpc: SessionMutationRpc,
  session_id: string,
  archived: boolean,
  expected_revision: string,
) {
  return rpc.call('session/setArchived', { session_id, archived, expected_revision });
}

export async function editHistory(
  rpc: RpcClient,
  draft: ReturnType<typeof createDraft>,
  state: () => SessionState | undefined,
  current: () => boolean,
  anchor_item_id: string,
  regenerate: boolean,
) {
  const before = state();
  if (!before?.history_head) return false;
  const { id: session_id, selected_branch_id: branch_id } = before.session;
  const input = draft.input();
  const original = await rpc.call<Input>('session/input', { session_id, branch_id, anchor_item_id });
  if (!current() || draft.input() !== input) return false;
  if (state()?.history_head !== before.history_head) throw new Error('会话已更新，请重新选择消息。');
  const restored = restoreInput(input, { input: original, mode: 'followup' });
  const edit = { anchor_item_id, expected_head: before.history_head };
  if (!(await draft.save({ ...restored, edit })) || !current()) return false;
  if (regenerate) await draft.submit(rpc, { session: session_id, branch: branch_id }, current);
  return !regenerate;
}
