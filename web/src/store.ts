import { createSignal } from 'solid-js';
import { Projection } from './state';
import type { Project, Models, SessionView, Content, Input } from './types';
export type CopyRequest = {
  source_session_id: string;
  session_id: string;
};
export type BranchRequest = {
  action: 'fork' | 'edit' | 'regenerate' | 'select';
  target: string;
  params: { branch_id: string; [key: string]: string };
};
export function persistSubmission(key: string, value: object) {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    throw new Error('无法保存本次操作身份，请检查浏览器存储后重试。');
  }
}
export function readPreference(key: string) {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
export function writePreference(key: string, value: string | null) {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    /* Optional local preferences. */
  }
}
function channel() {
  const [version, set] = createSignal(0);
  return { version, publish: () => set((v) => v + 1) };
}
export const header = channel(),
  projects = channel(),
  conversation = channel(),
  agents = channel(),
  messages = channel();
export const facts = new Projection();
export const projectRegistry = new Map<string, Project>();
export const cachedViews = facts.sessions;
let projectId: string | null = null;
export const ui = {
  get projects() {
    return [...projectRegistry.values()].filter((p) => !p.archived);
  },
  get project() {
    return projectId ? (projectRegistry.get(projectId) ?? null) : null;
  },
  set project(value: Project | null) {
    projectId = value?.id ?? null;
  },
  get view() {
    return this.session ? (facts.sessions.get(this.session) ?? null) : null;
  },
  session: null as string | null,
  draft: false,
  ready: false,
  sending: false,
  navigationBusy: false,
  openingSession: null as string | null,
  actionBusy: null as string | null,
  modelBusy: false,
  models: null as Models | null,
  message: '',
  attachments: [] as Extract<Content, { kind: 'image' }>[],
  uncertain: null as { id: string; session: string; branch: string; text: string; input: Input } | null,
  pendingCopy: null as CopyRequest | null,
  pendingBranch: null as BranchRequest | null,
  following: true,
  tailHoldUntil: 0,
  scrollTop: 0,
  version: 0,
  collapsedProjects: new Set<string>(),
  sessionLimits: new Map<string, number>(),
  historyStarts: new Map<string, string>(),
};
export const unread = new Set<string>();
export function observeView(view: SessionView) {
  const previous = cachedViews.get(view.id);
  if (previous?.active_message_id !== view.active_message_id && ui.session !== view.id) unread.add(view.id);
  cachedViews.set(view.id, view);
}
export function projectName(project: { directory: string; name?: string | null }) {
  return project.name || project.directory.split(/[\\/]/).filter(Boolean).at(-1) || project.directory;
}
export function isRunning(view?: SessionView) {
  return !!view?.active_message_id || !!view?.stopping;
}
export function phaseLabel(view?: SessionView | null) {
  return view?.stopping
    ? '正在停止'
    : facts.messages.get(view?.active_message_id ?? '')?.kind === 'compaction'
      ? '正在压缩'
      : view?.active_message_id
        ? '运行中'
        : '空闲';
}
export function sessionsFor(project: Project) {
  return [...cachedViews.values()]
    .filter((s) => s.project_id === project.id && !s.parent_id && !s.archived)
    .map((s) => ({ id: s.id, title: s.title || '新会话' }));
}
export function tailFollows() {
  return ui.following && performance.now() >= ui.tailHoldUntil;
}
