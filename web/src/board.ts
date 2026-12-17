import type { SessionSummary } from './session-wire';
import { agentStatuses } from './agent-status';
import { recentActivityOrder } from './session-order';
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
  limited: { label: '达到上限', icon: 'alert' },
  idle: { label: '空闲', icon: 'queue' },
} as const satisfies Record<string, { label: string; icon: BoardIcon }>;

export type BoardCardStatusKind = keyof typeof cardStatuses;
export type BoardCardStatus = { kind: BoardCardStatusKind } & (typeof cardStatuses)[BoardCardStatusKind];

type CatalogActivity = Pick<SessionSummary, 'status' | 'current_step'>;

function catalogStatus(session: CatalogActivity) {
  const body = session.current_step?.body;
  if (session.status === 'running' && body?.kind === 'tool' && body.waiting_for_agent) return 'attention';
  return session.status === 'idle' ? 'idle' : 'running';
}

export function catalogSessionOrder<T extends Pick<SessionSummary, 'status' | 'id' | 'updated_at'>>(
  a: T,
  b: T,
) {
  return Number(a.status === 'idle') - Number(b.status === 'idle') || recentActivityOrder(a, b);
}

/** Current execution takes precedence over the previous settled result. */
export function boardCardStatus(session: SessionSummary): BoardCardStatus {
  const result = session.last_result;
  let kind: BoardCardStatusKind;
  if (session.status === 'stopping') kind = 'stopping';
  else if (session.status === 'running')
    kind = catalogStatus(session) === 'attention' ? 'waiting' : 'running';
  else if (result?.kind === 'stopped') kind = result.reason.kind === 'max_tokens' ? 'limited' : 'completed';
  else kind = result?.kind ?? 'idle';
  return { kind, ...cardStatuses[kind] };
}

export type BoardSession = Pick<
  SessionSummary,
  | 'id'
  | 'project_id'
  | 'parent_id'
  | 'archived'
  | 'name'
  | 'title'
  | 'status'
  | 'active_started_at'
  | 'current_step'
  | 'updated_at'
>;

function searchableText(session: BoardSession) {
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

function matches(session: BoardSession, filters: BoardFilters, query: string) {
  return (
    (session.parent_id === null || filters.showChildren) &&
    (!filters.projectId || session.project_id === filters.projectId) &&
    (filters.status === 'all' || catalogStatus(session) === filters.status) &&
    (!query || searchableText(session).includes(query))
  );
}

export function filterAgents(sessions: readonly BoardSession[], filters: BoardFilters) {
  const query = filters.query.trim().toLowerCase();
  return sessions
    .filter((session) => !session.archived && matches(session, filters, query))
    .sort(catalogSessionOrder);
}
