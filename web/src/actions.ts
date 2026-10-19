import type { Project } from './types';
import type { Input } from './protocol';

// Components own interaction; the controller owns transport and session transactions.
export type AppActions = {
  duplicateSession: (source: string) => Promise<void>;
  branch: (action: 'fork' | 'edit' | 'regenerate' | 'select', messageOrBranchId: string) => Promise<void>;
  restoreInput: (input: Input) => void;
  confirmBranch: () => Promise<void>;
  confirmCopy: () => Promise<void>;
  setSessionMark: (id: string, mark: 'archived', value: boolean) => Promise<void>;
  renameSession: (id: string, title: string) => Promise<void>;
  deleteSession: (id: string) => Promise<void>;
  selectModel: (model: string) => Promise<void>;
  newDraft: (project: Project) => void;
  navigate: (project: Project, id: string) => Promise<void>;
  sessionAction: (action: 'cancel' | 'compact') => Promise<void>;
  setProjectCollapsed: (directory: string, collapsed: boolean) => void;
  removeProject: (directory: string) => void;
  addProject: (project: Project) => Promise<void>;
  refreshProjects: () => Promise<void>;
  refreshStatus: () => Promise<void>;
  copyText: (text: string) => Promise<void>;
  submit: (event: SubmitEvent) => Promise<void>;
  inputChanged: () => void;
  jumpToMessage: (id: string) => void;
  returnToBottom: () => void;
  pauseTailFollow: () => void;
};
export let actions: AppActions;
export function bindActions(value: AppActions) {
  actions = value;
}
