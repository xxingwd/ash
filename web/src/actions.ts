import type { HistoryReader } from './history-reader';
import type { Project, Models, TurnCursor } from './protocol';
import type { BranchAction, SessionView } from './session-view';
import type { PaneId } from './pane-target';
import type { BoardFilters } from './pane-state';

/** The pane and session that started an operation. Responses keep this, they do not look up "current". */
export type PaneOrigin = { paneId: PaneId; view: SessionView };

export type ArchiveBatch = {
  project_id: string;
  sessions: readonly { session_id: string; expected_revision: string }[];
};

// Components own interaction; commands own transport and session transactions.
type AppActions = {
  history: Pick<HistoryReader, 'loadPage' | 'error' | 'invalidate'>;
  duplicateSession: (source: string) => Promise<void>;
  branch: (action: BranchAction, targetId: string, origin: PaneOrigin) => Promise<void>;
  forkAt: (cursor: TurnCursor, origin: PaneOrigin) => Promise<void>;
  confirmBranch: (origin: PaneOrigin) => Promise<void>;
  confirmCopy: (origin: PaneOrigin) => Promise<void>;
  setSessionArchived: (id: string, value: boolean) => Promise<void>;
  archiveSessions: (batch: ArchiveBatch) => Promise<void>;
  renameSession: (id: string, title: string) => Promise<void>;
  deleteSession: (id: string) => Promise<void>;
  selectModel: (model: string, origin: PaneOrigin) => Promise<void>;
  refreshModels: () => Promise<Models | undefined>;
  reorderProject: (id: string, beforeProjectId: string | null) => Promise<void>;
  openProject: (project: Project) => void;
  navigate: (project: Project, id: string) => void;
  openBot: (project: Project, id: string, botId?: string) => void;
  sessionAction: (action: 'cancel' | 'compact', origin: PaneOrigin) => Promise<void>;
  removeProject: (directory: string) => void;
  addProject: (project: Project) => Promise<void>;
  refresh: () => Promise<void>;
  copyText: (text: string) => Promise<boolean>;
  submit: (event: SubmitEvent, origin: PaneOrigin) => Promise<void>;
  draftChanged: (view: SessionView) => void;
  showBoard: () => void;
  showSessions: () => void;
  showBots: () => void;
  retrySessionRoute: () => void;
  sessionUnavailable: (id: string) => void;
  previewSession: (id: string) => Promise<SessionView | null>;
  filterBoard: (patch: Partial<BoardFilters>) => void;
};
export let actions: AppActions;
export function bindActions(value: AppActions) {
  actions = value;
}
