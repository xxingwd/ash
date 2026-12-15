import type { SessionSummary } from './session-wire';

type CompletionState = Pick<
  SessionSummary,
  | 'status'
  | 'active_started_at'
  | 'selected_branch_id'
  | 'current_step'
  | 'parent_id'
  | 'archived'
  | 'queued'
  | 'last_result'
>;

export function sessionCompletion(previous: CompletionState | undefined, session: CompletionState) {
  if (
    !previous?.active_started_at ||
    previous.status === 'idle' ||
    session.status !== 'idle' ||
    previous.selected_branch_id !== session.selected_branch_id ||
    previous.current_step?.body.kind === 'summary' ||
    session.parent_id ||
    session.archived ||
    session.queued
  )
    return;
  switch (session.last_result?.kind) {
    case 'stopped':
      return '任务已完成';
    case 'failed':
      return '任务执行失败，请查看会话';
  }
}
