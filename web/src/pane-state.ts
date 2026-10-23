import { agentStatuses } from './agent-status';

/** Reading state belongs to a pane instance and its target, not the shared session. */
export type PaneReading = {
  sessionId: string;
  following: boolean;
  tailHoldUntil: number;
  scrollTop: number;
  historyStart?: string;
  /** Conversation consumes this and scrolls its own host. */
  jumpTo?: string;
  /** Composer consumes this and focuses its own input. */
  focus?: 'caret' | 'end';
  expanded: Set<string>;
};

const readings = new Map<string, PaneReading>();

function key(paneId: string, sessionId: string) {
  return `${paneId}\0${sessionId}`;
}

export function readingFor(paneId: string, sessionId: string): PaneReading {
  const id = key(paneId, sessionId);
  let reading = readings.get(id);
  if (!reading) {
    reading = {
      sessionId,
      following: true,
      tailHoldUntil: 0,
      scrollTop: 0,
      expanded: new Set(),
    };
    readings.set(id, reading);
  }
  return reading;
}

export function forgetReadings(sessionId: string) {
  for (const [id, reading] of readings) if (reading.sessionId === sessionId) readings.delete(id);
}

export function requestPaneFocus(paneId: string, sessionId: string, selectEnd = false) {
  readingFor(paneId, sessionId).focus = selectEnd ? 'end' : 'caret';
}

export function paneDomId(paneId: string, name: string) {
  return paneId === 'primary' ? name : `${name}-${paneId}`;
}

export function messageDomId(paneId: string, messageId: string) {
  return paneId === 'primary' ? `message-${messageId}` : `message-${paneId}-${messageId}`;
}

export const boardStatuses = {
  all: '全部状态',
  ...agentStatuses,
} as const;
export type BoardStatus = keyof typeof boardStatuses;

export function boardStatus(value: unknown): BoardStatus {
  return typeof value === 'string' && Object.hasOwn(boardStatuses, value) ? (value as BoardStatus) : 'all';
}
export type BoardFilters = {
  projectId: string | null;
  query: string;
  status: BoardStatus;
};

export function boardFilters(): BoardFilters {
  try {
    const saved = JSON.parse(localStorage.getItem('ash.board.filters') || 'null');
    return {
      projectId: typeof saved?.projectId === 'string' ? saved.projectId : null,
      query: typeof saved?.query === 'string' ? saved.query : '',
      status: boardStatus(saved?.status),
    };
  } catch {
    return { projectId: null, query: '', status: 'all' };
  }
}

export function saveBoardFilters(filters: BoardFilters) {
  try {
    localStorage.setItem('ash.board.filters', JSON.stringify(filters));
  } catch {
    /* Optional local preferences. */
  }
}
