import { expect, test } from 'vite-plus/test';
import { firstMessage, submitMessage } from './session-submission';
import type { RpcClient } from './rpc-client';
import type { Input } from './protocol';

const input: Input = { content: [{ kind: 'text', text: 'hello' }] };

test('first message omits the default branch and carries a new branch choice', async () => {
  const defaults = firstMessage('project', 'model', input);
  expect(defaults).not.toHaveProperty('git_branch');
  expect(defaults).not.toHaveProperty('child_model');
  const branch = { kind: 'new' as const, name: 'feat/new-session' };
  const request = firstMessage('project', 'model', input, { git_branch: branch, child_model: 'test/other' });
  expect(request.git_branch).toEqual(branch);
  const calls: { method: string; params: object }[] = [];
  const rpc = {
    call: async (method: string, params: object) => {
      calls.push({ method, params });
      return { session_id: request.session_id, branch_id: 'branch', input_item_id: request.input_item_id };
    },
  } as unknown as RpcClient;
  await submitMessage(rpc, request);
  const { kind, ...params } = request;
  expect(kind).toBe('start');
  expect(calls).toEqual([{ method: 'session/start', params }]);
  expect(params).toMatchObject({ git_branch: branch, child_model: 'test/other' });
});
