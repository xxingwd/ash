import { agentStatuses } from './agent-status';
import { writePreference } from './preferences';
import type { ThoughtReading } from './thought';
import type { PaneId } from './pane-target';
import type { ProcessCursor } from './protocol';

export const historyPageSize = 40;
export const historyBatchSize = 5;

export type ProcessReading = { top: number; following: boolean; anchor?: ProcessCursor; offset?: number };
export type MessageReading = {
  disclosure?: { running: boolean; open: boolean };
  /** The turn uses one process window; '' is its reading key. */
  processSegments?: Map<string, ProcessReading>;
  /** Selected only by reader activity, never by saving or disposing hosts. */
  activeProcessSegment?: string;
  scrolls: Map<string, { top: number; left: number }>;
};

/** Reading state belongs to a pane instance and its target, not the shared session. */
export type PaneReading = {
  targetKey: string;
  following: boolean;
  scrollTop: number;
  anchor?: { messageId: string; offset: number };
  historyStart?: string;
  /** Consumed by the viewport controller after mounting the target in a measurable viewport. */
  jumpTo?: string;
  /** Composer consumes this and focuses its own input. */
  focus?: 'caret' | 'end';
  expanded: Set<string>;
  thoughts: Map<string, ThoughtReading>;
  messages: Map<string, MessageReading>;
};

const readings = new Map<string, PaneReading>();

function key(paneId: PaneId, targetKey: string) {
  return `${paneId}\0${targetKey}`;
}

export function readingFor(paneId: PaneId, targetKey: string): PaneReading {
  const id = key(paneId, targetKey);
  let reading = readings.get(id);
  if (!reading) {
    reading = {
      targetKey,
      following: true,
      scrollTop: 0,
      expanded: new Set(),
      thoughts: new Map(),
      messages: new Map(),
    };
    readings.set(id, reading);
  }
  return reading;
}

export function stopFollowing(reading: PaneReading) {
  reading.following = false;
}

export function forgetReadings(targetKey: string) {
  for (const [id, reading] of readings) if (reading.targetKey === targetKey) readings.delete(id);
}

export function requestPaneFocus(paneId: PaneId, targetKey: string, selectEnd = false) {
  readingFor(paneId, targetKey).focus = selectEnd ? 'end' : 'caret';
}

export function paneDomId(paneId: PaneId, name: string) {
  return paneId === 'primary' ? name : `${name}-${paneId}`;
}

export function messageDomId(paneId: PaneId, messageId: string) {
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
  showChildren: boolean;
};

let currentFilters: BoardFilters | undefined;

export function boardFilters(): BoardFilters {
  return (currentFilters ??= loadBoardFilters());
}

function loadBoardFilters(): BoardFilters {
  try {
    const saved = JSON.parse(localStorage.getItem('ash.board.filters') || 'null');
    return {
      projectId: typeof saved?.projectId === 'string' ? saved.projectId : null,
      query: typeof saved?.query === 'string' ? saved.query : '',
      status: boardStatus(saved?.status),
      showChildren: saved?.showChildren === true,
    };
  } catch {
    return { projectId: null, query: '', status: 'all', showChildren: false };
  }
}

export function saveBoardFilters(filters: BoardFilters) {
  currentFilters = filters;
  writePreference('ash.board.filters', JSON.stringify(filters));
}
