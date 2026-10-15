import type { Project } from './types';

// Components own interaction; the controller owns transport and session transactions.
export type AppActions = {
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
  jumpToTurn: (id: string) => void;
  returnToBottom: () => void;
  pauseTailFollow: () => void;
};
export let actions: AppActions;
export function bindActions(value: AppActions) {
  actions = value;
}
