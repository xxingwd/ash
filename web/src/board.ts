import type { Session } from './protocol';
import { agentStatus, agentStatuses } from './agent-status';
import { sessionOrder } from './session-order';
import { displayToolName } from './tool-display';

export const boardStatuses = { all: '全部状态', ...agentStatuses } as const;
export type BoardStatus = keyof typeof boardStatuses;
export function boardStatus(value: unknown): BoardStatus {
  return typeof value === 'string' && Object.hasOwn(boardStatuses, value) ? (value as BoardStatus) : 'all';
}
export type BoardFilters = {
  projectId: string | null;
  query: string;
  status: BoardStatus;
  showChildren: boolean;
};
type BoardIcon = 'stop' | 'refresh' | 'workflow' | 'check' | 'alert' | 'queue';

const cardStatuses = {
  stopping: { label: '正在停止', icon: 'stop' },
  running: { label: '运行中', icon: 'refresh' },
  waiting: { label: '等待中', icon: 'workflow' },
  completed: { label: '已完成', icon: 'check' },
  failed: { label: '执行失败', icon: 'alert' },
  cancelled: { label: '已取消', icon: 'stop' },
  interrupted: { label: '已中断', icon: 'alert' },
  limited: { label: '达到上限', icon: 'alert' },
  yielded: { label: '已让出', icon: 'workflow' },
  idle: { label: '空闲', icon: 'queue' },
} as const satisfies Record<string, { label: string; icon: BoardIcon }>;

export type BoardCardStatusKind = keyof typeof cardStatuses;
export type BoardCardStatus = { kind: BoardCardStatusKind } & (typeof cardStatuses)[BoardCardStatusKind];

/** Effective card state from session facts; callers may override active phase labels. */
export function boardCardStatus(session: Session): BoardCardStatus {
  let kind: BoardCardStatusKind;
  if (session.stopping) {
    kind = 'stopping';
  } else if (session.active_message_id) {
    kind = agentStatus(session) === 'attention' ? 'waiting' : 'running';
  } else {
    const result = session.last_result;
    switch (result?.kind) {
      case 'stopped':
        kind = result.reason === 'max_tokens' ? 'limited' : 'completed';
        break;
      case 'truncated':
        kind = 'limited';
        break;
      case 'failed':
      case 'cancelled':
      case 'interrupted':
      case 'yielded':
        kind = result.kind;
        break;
      case 'preserved':
        kind = 'idle';
        break;
      case undefined:
        kind = 'idle';
    }
  }
  return { kind, ...cardStatuses[kind] };
}

function searchableText(session: Session) {
  const body = session.current_step?.body;
  const step =
    body?.kind === 'tool'
      ? `${body.name}\n${displayToolName(body.name)}`
      : body?.kind === 'image'
        ? body.alt
        : body?.kind === 'text' || body?.kind === 'reasoning'
          ? body.text
          : '';
  return [session.title, session.name, step].filter(Boolean).join('\n').toLowerCase();
}

function matches(session: Session, filters: BoardFilters, query: string) {
  return (
    (filters.showChildren || !session.parent_id) &&
    (!filters.projectId || session.project_id === filters.projectId) &&
    (filters.status === 'all' || agentStatus(session) === filters.status) &&
    (!query || searchableText(session).includes(query))
  );
}

/** Stable IDs preserve cards while priority or activity changes. */
export function filterAgents(sessions: readonly Session[], filters: BoardFilters): string[] {
  const query = filters.query.trim().toLowerCase();
  return sessions
    .filter((session) => !session.archived && matches(session, filters, query))
    .sort(sessionOrder)
    .map((session) => session.id);
}
