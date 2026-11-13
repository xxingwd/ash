import type { Session } from './protocol';

/** Unread receipts also apply to child agents; branch changes and compaction stay quiet. */
export function hasNewResult(previous: Session | undefined, next: Session) {
  return (
    !!previous?.active_message_id &&
    !next.active_message_id &&
    !!next.last_result &&
    previous.selected_branch_id === next.selected_branch_id &&
    previous.current_step?.body.kind !== 'summary'
  );
}

/** Compare canonical facts, so overlapping subscriptions and reconnect snapshots deduplicate naturally. */
export function completionText(previous: Session | undefined, next: Session) {
  if (
    !previous?.active_message_id ||
    previous.selected_branch_id !== next.selected_branch_id ||
    next.active_message_id ||
    next.parent_id ||
    next.archived ||
    (next.queued > 0 && next.dispatch_enabled)
  )
    return;
  switch (next.last_result?.kind) {
    case 'stopped':
      return '任务已完成';
    case 'failed':
      return '任务执行失败，请查看会话';
    case 'interrupted':
    case 'truncated':
      return '任务已中断，请查看会话';
    case 'cancelled':
    case 'yielded':
    case 'preserved':
      return;
  }
}
