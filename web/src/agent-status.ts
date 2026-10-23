import type { Session } from './protocol';

export const agentStatuses = {
  running: '运行中',
  idle: '空闲',
  attention: '等待中',
} as const;
export type AgentStatus = keyof typeof agentStatuses;

/** A coarse display hint from session facts, also used outside the board. */
export function agentStatus(session?: Session | null): AgentStatus {
  const body = session?.current_step?.body;
  if (
    session?.active_message_id &&
    body?.kind === 'tool' &&
    body.name === 'wait_agent' &&
    body.progress.kind === 'running'
  )
    return 'attention';
  return session?.active_message_id || session?.stopping ? 'running' : 'idle';
}
