import { createSignal } from 'solid-js';
import { createTranscript } from './state';
import type { Pending, Project, ProjectEntry, SessionView, Phase, ExecutionStatus, Models } from './types';

export function readPreference(key: string): string | null {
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
    /* Storage is optional. */
  }
}
function readList(key: string): unknown[] {
  try {
    const value: unknown = JSON.parse(readPreference(key) ?? 'null');
    return Array.isArray(value) ? value : [];
  } catch {
    return [];
  }
}
export const ui = {
  projects: [] as Project[],
  project: null as Project | null,
  session: null as string | null,
  draft: false,
  view: null as SessionView | null,
  transcript: createTranscript(),
  pending: [] as Pending[],
  source: null as EventSource | null,
  version: 0,
  selectedAgent: null as string | null,
  filter: 'all',
  ready: false,
  sending: false,
  navigationBusy: false,
  openingSession: null as string | null,
  actionBusy: null as 'cancel' | 'compact' | null,
  models: null as Models | null,
  modelBusy: false,
  message: '',
  frame: null as number | null,
  projectRequest: 0,
  reconnectTimer: null as ReturnType<typeof setTimeout> | null,
  reconnectAttempts: 0,
  following: true,
  // User disclosure toggles opt out of tail-follow until this time.
  tailHoldUntil: 0,
  scrollTop: 0,
  baselineLoaded: false,
  openProjects: readList('ash.web-projects').filter(
    (entry): entry is ProjectEntry =>
      !!entry && typeof entry === 'object' && 'directory' in entry && typeof entry.directory === 'string',
  ),
  collapsedProjects: new Set(
    readList('ash.web-collapsed-projects').filter((value): value is string => typeof value === 'string'),
  ),
  sessionLimits: new Map<string, number>(),
};
export const cachedViews = new Map<string, SessionView>();
export const outboxes = new Map<string, Pending[]>();
export let disclosures = new Map<string, boolean>();
export function setDisclosures(value: Map<string, boolean>) {
  disclosures = value;
}
export const TAIL_HOLD_MS = 1000;
export function pauseTailFollow(duration = TAIL_HOLD_MS) {
  ui.following = false;
  ui.tailHoldUntil = performance.now() + duration;
}
export function tailFollows(now = performance.now()) {
  return ui.following && now >= ui.tailHoldUntil;
}
export function workspaceKey() {
  return ui.session ?? (ui.draft ? `draft:${ui.project?.directory}` : 'welcome');
}
export type Workspace = Pick<
  typeof ui,
  | 'session'
  | 'project'
  | 'draft'
  | 'transcript'
  | 'pending'
  | 'ready'
  | 'following'
  | 'scrollTop'
  | 'selectedAgent'
  | 'filter'
  | 'baselineLoaded'
  | 'projects'
> & { disclosures: Map<string, boolean> };
export const workspaces = new Map<string, Workspace>();
export function saveWorkspace() {
  const key = workspaceKey();
  workspaces.delete(key);
  workspaces.set(key, {
    session: ui.session,
    project: ui.project,
    draft: ui.draft,
    transcript: ui.transcript,
    pending: ui.pending,
    ready: ui.ready,
    following: ui.following,
    scrollTop: ui.scrollTop,
    selectedAgent: ui.selectedAgent,
    filter: ui.filter,
    baselineLoaded: ui.baselineLoaded,
    projects: ui.projects,
    disclosures,
  });
  while (workspaces.size > 4) workspaces.delete(workspaces.keys().next().value!);
}
export const unread = new Set(
  readList('ash.web-unread').filter((id): id is string => typeof id === 'string'),
);
export function markRead(id: string) {
  if (!unread.delete(id)) return;
  writePreference('ash.web-unread', JSON.stringify([...unread]));
}
export function observeView(view: SessionView, reading = false) {
  const previous = cachedViews.get(view.id);
  if (reading) markRead(view.id);
  else if (
    previous &&
    ((view.last_turn && view.last_turn !== previous.last_turn) ||
      (['running', 'cancelling'].includes(previous.phase) && !isRunning(view) && view.last_result))
  ) {
    unread.add(view.id);
    writePreference('ash.web-unread', JSON.stringify([...unread]));
  }
  cachedViews.set(view.id, view);
}
export function isRunning(view: SessionView | undefined) {
  return !!view && ['running', 'cancelling', 'compacting', 'closing'].includes(view.phase);
}
export const conversationNodes = new Map<string, HTMLElement>();
export let revealEntry = (_id: string) => {};
export function setRevealEntry(reveal: (id: string) => void) {
  revealEntry = reveal;
}

// Publish once after an event transaction. Signals leave the transport and replay reducer
// independent of component lifecycle, while Solid retains keyed rows and turns.
function channel() {
  const [version, setVersion] = createSignal(0);
  return { version, publish: () => setVersion((value) => value + 1) };
}
export const header = channel();
export const projects = channel();
export const conversation = channel();
export const agents = channel();
export const messages = channel();
const phaseLabels: Record<Phase, string> = {
  idle: '空闲',
  running: '运行中',
  cancelling: '正在停止',
  compacting: '正在压缩',
  closing: '正在关闭',
  closed: '已关闭',
};
export function phaseLabel(phase: Phase | null | undefined): string {
  return phase ? phaseLabels[phase] : '不可用';
}
const statusLabels: Record<ExecutionStatus, string> = {
  stopped: '完成',
  yielded: '交出控制',
  cancelled: '取消',
  failed: '失败',
  interrupted: '中断',
  truncated: '输出截断',
};
export function statusLabel(status: ExecutionStatus | null | undefined): string {
  return status ? statusLabels[status] : '—';
}
export function projectName(project: ProjectEntry) {
  return project.name || project.directory.split(/[\\/]/).filter(Boolean).at(-1) || project.directory;
}
export function sessionsFor(project: Project) {
  const saved = project.sessions.map((session) => ({
    id: session.session_id,
    title: session.title || '新会话',
  }));
  for (const view of project.active_sessions ?? [])
    if (!saved.some((entry) => entry.id === view.id))
      saved.unshift({ id: view.id, title: view.title || '新会话' });
  if (
    ui.session &&
    ui.project?.directory === project.directory &&
    !saved.some((entry) => entry.id === ui.session)
  )
    saved.unshift({ id: ui.session, title: ui.view?.title || '新会话' });
  return saved;
}
export function agentList() {
  return ui.view
    ? [{ ...ui.view, name: 'root', profile: '当前会话' }, ...(ui.view.collaboration?.agents ?? [])]
    : [];
}
