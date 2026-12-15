import { expect, test } from 'vite-plus/test';
import { sessionCompletion } from './session-completion';

test('notifies only for a newly completed root execution in the same branch', () => {
  const idle = {
    status: 'idle',
    active_started_at: null,
    selected_branch_id: 'branch',
    current_step: null,
    parent_id: null,
    archived: false,
    queued: 0,
    last_result: { kind: 'stopped', reason: { kind: 'end_turn' } },
  } as const;
  const active = { ...idle, status: 'running', active_started_at: '2026-12-10T00:00:00Z' } as const;
  expect(sessionCompletion(active, idle)).toBe('任务已完成');
  expect(sessionCompletion(undefined, idle)).toBeUndefined();
  expect(sessionCompletion(idle, idle)).toBeUndefined();
  expect(sessionCompletion(active, { ...idle, selected_branch_id: 'other' })).toBeUndefined();
  expect(sessionCompletion(active, { ...idle, last_result: { kind: 'cancelled' } })).toBeUndefined();
  expect(
    sessionCompletion(
      {
        ...active,
        current_step: { id: 'summary', body: { kind: 'summary', phase: 'running' } },
      },
      idle,
    ),
  ).toBeUndefined();
});
