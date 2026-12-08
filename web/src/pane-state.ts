import { createStore } from 'solid-js/store';
import { boardStatus, type BoardFilters } from './board';
export { boardStatus, boardStatuses, type BoardStatus, type BoardFilters } from './board';
import { writePreference } from './preferences';
import type { PaneId } from './pane-target';

export const historyPageSize = 40;
export const historyBatchSize = 5;

type ProcessReading = { top: number; following: boolean; anchor?: { itemId: string; offset: number } };
type DisclosureKey = `${string}:${'running' | 'finished'}`;

export function disclosureKey(id: string, running: boolean): DisclosureKey {
  return `${id}:${running ? 'running' : 'finished'}`;
}

export type PaneJump = { turnId: string; itemId?: string };

/** Reading state belongs to a pane instance and its target, not the shared session. */
export type PaneReading = {
  targetKey: string;
  following: boolean;
  scrollTop: number;
  anchor?: PaneJump & { offset: number };
  /** Composer consumes this and focuses its own input. */
  focus?: 'caret' | 'end';
  /** The latest fresh submission may animate once when its bubble reaches this pane. */
  sentInput?: string;
  expanded: Set<string>;
  disclosures: Partial<Record<DisclosureKey, boolean>>;
  setDisclosure: (key: DisclosureKey, open: boolean) => void;
  processes: Map<string, ProcessReading>;
  inputs: Map<string, { top: number }>;
};

const readings = new Map<string, PaneReading>();

function key(paneId: PaneId, targetKey: string) {
  return `${paneId}\0${targetKey}`;
}

export function readingFor(paneId: PaneId, targetKey: string): PaneReading {
  const id = key(paneId, targetKey);
  let reading = readings.get(id);
  if (!reading) {
    const [disclosures, setDisclosure] = createStore<PaneReading['disclosures']>({});
    reading = {
      targetKey,
      following: true,
      scrollTop: 0,
      expanded: new Set(),
      disclosures,
      setDisclosure,
      processes: new Map(),
      inputs: new Map(),
    };
    readings.set(id, reading);
  }
  return reading;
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

export function itemDomId(paneId: PaneId, itemId: string) {
  return paneId === 'primary' ? `item-${itemId}` : `item-${paneId}-${itemId}`;
}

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
