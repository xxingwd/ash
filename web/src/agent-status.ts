import type { Session } from './protocol';

export const agentStatuses = {
  running: '运行中',
  idle: '空闲',
  attention: '等待中',
} as const;
type AgentStatus = keyof typeof agentStatuses;

export type SessionActivity = Pick<Session, 'active_turn_id' | 'stopping' | 'current_step'>;

/** A coarse display hint from session facts, also used outside the board. */
export function agentStatus(session?: SessionActivity | null): AgentStatus {
  const body = session?.current_step?.body;
  if (session?.active_turn_id && body?.kind === 'tool' && body.waiting_for_agent) return 'attention';
  return session?.active_turn_id || session?.stopping ? 'running' : 'idle';
}
