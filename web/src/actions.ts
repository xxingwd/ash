import type { Project } from './protocol';
import type { SessionView } from './session-view';
import type { PaneId } from './pane-target';

/** The pane and session that started an operation. Responses keep this, they do not look up "current". */
export type PaneOrigin = { paneId: PaneId; view: SessionView };

type BranchAction = 'fork' | 'edit' | 'regenerate' | 'select';

// Components own interaction; commands own transport and session transactions.
type AppActions = {
  duplicateSession: (source: string) => Promise<void>;
  branch: (action: BranchAction, messageOrBranchId: string, origin: PaneOrigin) => Promise<void>;
  confirmBranch: (origin: PaneOrigin) => Promise<void>;
  confirmCopy: (origin: PaneOrigin) => Promise<void>;
  setSessionMark: (id: string, mark: 'archived', value: boolean) => Promise<void>;
  renameSession: (id: string, title: string) => Promise<void>;
  deleteSession: (id: string) => Promise<void>;
  selectModel: (model: string, origin: PaneOrigin) => Promise<void>;
  newDraft: (project: Project) => void;
  navigate: (project: Project, id: string) => void;
  sessionAction: (action: 'cancel' | 'compact', origin: PaneOrigin) => Promise<void>;
  rootAction: (action: 'stop' | 'resume', origin: PaneOrigin) => Promise<void>;
  setProjectCollapsed: (directory: string, collapsed: boolean) => void;
  removeProject: (directory: string) => void;
  addProject: (project: Project) => Promise<void>;
  refresh: () => Promise<void>;
  copyText: (text: string) => Promise<void>;
  submit: (event: SubmitEvent, origin: PaneOrigin) => Promise<void>;
  inputChanged: (view: SessionView | null) => void;
  jumpToMessage: (id: string, origin: PaneOrigin) => void;
  showBoard: () => void;
  showSessions: () => void;
  previewSession: (id: string) => void;
  openPreviewed: () => void;
  closePreview: () => void;
  filterBoard: (patch: {
    projectId?: string | null;
    query?: string;
    status?: 'all' | 'running' | 'idle' | 'attention';
  }) => void;
};
export let actions: AppActions;
export function bindActions(value: AppActions) {
  actions = value;
}
