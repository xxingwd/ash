import { boardStatus, type BoardFilters } from './board';
export { boardStatus, boardStatuses, type BoardStatus, type BoardFilters } from './board';
import { writePreference } from './preferences';
export type PaneId = 'primary' | 'preview';

export function paneDomId(paneId: PaneId, name: string) {
  return paneId === 'primary' ? name : `${name}-${paneId}`;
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
