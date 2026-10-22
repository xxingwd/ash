import { createSignal } from 'solid-js';
import { Projection } from './state';
import { emptyLocalState, type SessionView } from './session-view';
import { rpc } from './rpc';
import { subscriptions } from './subscriptions';
import type { Project, Models, Session } from './protocol';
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
export const ui = {
  get projects() {
    return [...projectRegistry.values()].filter((p) => !p.archived);
  },
  get project() {
    return this.current ? (projectRegistry.get(this.current.projectId) ?? null) : null;
  },
  get view() {
    return this.session ? (facts.sessions.get(this.session) ?? null) : null;
  },
  current: null as SessionView | null,
  get session() {
    return this.current && !this.current.draft ? this.current.id : null;
  },
  get draft() {
    return this.current?.draft ?? false;
  },
  get local() {
    return this.current ?? emptyLocalState;
  },
  get ready() {
    return (
      rpc.connected &&
      (this.draft || (!!this.session && subscriptions.isReady({ kind: 'session', session_id: this.session })))
    );
  },
  models: null as Models | null,
  collapsedProjects: new Set<string>(),
  sessionLimits: new Map<string, number>(),
};
export const unread = new Set<string>();
export function observeView(view: Session) {
  const previous = facts.sessions.get(view.id);
  if (previous?.active_message_id !== view.active_message_id && ui.session !== view.id) unread.add(view.id);
}
export function projectName(project: { directory: string; name?: string | null }) {
  return project.name || project.directory.split(/[\\/]/).filter(Boolean).at(-1) || project.directory;
}
export function isRunning(view?: Session) {
  return !!view?.active_message_id || !!view?.stopping;
}
export function phaseLabel(view?: Session | null) {
  return view?.stopping
    ? '正在停止'
    : facts.messages.get(view?.active_message_id ?? '')?.kind === 'compaction'
      ? '正在压缩'
      : view?.active_message_id
        ? '运行中'
        : '空闲';
}
export function sessionsFor(project: Project) {
  return [...facts.sessions.values()]
    .filter((s) => s.project_id === project.id && !s.parent_id && !s.archived)
    .map((s) => ({ id: s.id, title: s.title || '新会话' }));
}
