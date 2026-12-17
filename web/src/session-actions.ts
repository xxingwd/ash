import { v4 as newId } from 'uuid';
import { readRecovery, writeRecovery } from './recovery';

export type SessionMutationRpc = {
  call(method: 'session/copy' | 'session/setArchived', params: object): Promise<null>;
};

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
