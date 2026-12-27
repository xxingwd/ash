import { v4 as newId } from 'uuid';
import type { Input } from './protocol';
import type { PendingRequest, Edit, StartOptions } from './recovery';
import type { RpcClient } from './rpc-client';

export function followup(branch_id: string, input: Input, edit?: Edit): PendingRequest {
  if (edit) return { kind: 'fork', branch_id, input_item_id: newId(), input, ...edit };
  return { kind: 'send', branch_id, input_item_id: newId(), input, mode: 'followup' };
}

export function firstMessage(
  project_id: string,
  model: string,
  input: Input,
  { git_branch, child_model }: StartOptions = {},
): Extract<PendingRequest, { kind: 'start' }> {
  return {
    kind: 'start',
    project_id,
    session_id: newId(),
    input_item_id: newId(),
    model,
    input,
    ...(git_branch?.kind === 'new' ? { git_branch } : {}),
    ...(child_model ? { child_model } : {}),
  };
}

export async function submitMessage(rpc: RpcClient, request: PendingRequest) {
  const { kind, ...params } = request;
  if (kind !== 'start') {
    await rpc.call<null>(kind === 'fork' ? 'session/fork' : 'session/send', params);
    return;
  }
  const receipt = await rpc.call<{ session_id: string }>('session/start', params);
  return receipt.session_id;
}
