import 'fake-indexeddb/auto';
import { openDB } from 'idb';
import { afterEach, beforeEach, describe, it, expect, vi } from 'vite-plus/test';
import {
  facts,
  openedProject,
  openedSession,
  phaseLabel,
  projectRegistry,
  projects,
  orderProjects,
  sessionsFor,
  sessionsByProject,
  ui,
  unread,
  observeView,
  outcomeLabel,
  sessionChildren,
  sessionDescendantCounts,
  visibleSessionIds,
  paneShows,
  previewView,
  previewSessionId,
  sessionWatched,
} from './store';
import {
  visitProject,
  visitSession,
  finishStart,
  saveStart,
  messageInput,
  projectViews,
  sessionViews,
} from './session-view';
import type { Session } from './protocol';

const putSession = (view: Session) => facts.putSession(view);

beforeEach(() => {
  vi.stubGlobal('localStorage', { getItem: () => null, removeItem: vi.fn() });
});
afterEach(() => vi.unstubAllGlobals());
afterEach(async () => {
  const db = await openDB('ash-recovery', 1, {
    upgrade(database) {
      database.createObjectStore('recovery');
    },
  });
  await db.clear('recovery');
  db.close();
  projectViews.clear();
  sessionViews.clear();
});
describe('session activity ordering', () => {
  const project = { id: 'p', directory: '/tmp/project', name: null, archived: false };
  const session = (id: string, updated_at: string, extra: Partial<Session> = {}): Session => ({
    id,
    project_id: project.id,
    workspace_id: project.id,
    parent_id: null,
    root_id: id,
    selected_branch_id: `${id}-branch`,
    name: 'root',
    title: id,
    model: 'p/m',
    profile: null,
    archived: false,
    revision: '0',
    origin: null,
    created_at: '2026-10-01T00:00:00.000000000Z',
    updated_at,
    active_turn_id: null,
    active_started_at: null,
    last_result: null,
    queued: 0,
    dispatch_enabled: false,
    bot_enabled: null,
    stopping: false,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    current_step: null,
    child_count: 0,
    ...extra,
  });
  const order = () => sessionsFor(project).map((s) => s.id);
  afterEach(() => {
    facts.resetInstance();
    unread.clear();
  });

  it('groups current root sessions by project with the same ordering and titles', () => {
    const other = { ...project, id: 'other' };
    const rows = [
      session('old', '1', { title: '' }),
      session('running', '0', { active_turn_id: 'run' }),
      session('recent', '9'),
      session('child', '9', { parent_id: 'old' }),
      session('archived', '9', { archived: true }),
      session('other', '5', { project_id: other.id }),
    ];
    for (const row of rows) putSession(row);
    let grouped = sessionsByProject();
    expect(grouped.get(project.id)).toEqual(sessionsFor(project));
    expect(grouped.get(other.id)).toEqual(sessionsFor(other));
    expect(grouped.get(project.id)?.map((row) => row.id)).toEqual(['running', 'recent', 'old']);
    expect(grouped.get(project.id)?.at(-1)?.title).toBe('新会话');

    putSession({ ...rows[2], archived: true, revision: '1' });
    putSession({ ...rows[5], project_id: project.id, revision: '1' });
    grouped = sessionsByProject();
    expect(grouped.get(project.id)).toEqual(sessionsFor(project));
    expect(grouped.get(other.id)).toBeUndefined();
    expect(grouped.get(project.id)?.map((row) => row.id)).toEqual(['running', 'other', 'old']);
  });

  it('prioritizes running sessions and orders each tier by activity regardless of unread results', () => {
    const rows = [
      session('idle', '9'),
      session('running-old', '1', { active_turn_id: 'r1' }),
      session('unread-old', '2'),
      session('running-new', '5', { active_turn_id: 'r2' }),
      session('unread-running', '4', { active_turn_id: 'r3' }),
    ];
    unread.add('unread-old');
    unread.add('unread-running');
    for (const row of rows) putSession(row);
    const expected = ['running-new', 'unread-running', 'running-old', 'idle', 'unread-old'];
    expect(order()).toEqual(expected);
    unread.clear();
    expect(order()).toEqual(expected);
  });

  it('marks only new execution results unread and keeps unread when the next execution starts', () => {
    const idle = session('s', '1');
    putSession(idle);
    const running = { ...idle, active_turn_id: 'execution' };
    observeView(running);
    expect(unread.has('s')).toBe(false);
    putSession(running);
    const finished = { ...idle, last_result: { kind: 'stopped' as const, reason: 'end_turn' as const } };
    observeView(finished);
    expect(unread.has('s')).toBe(true);
    putSession(finished);
    observeView({ ...running, active_turn_id: 'next' });
    expect(unread.has('s')).toBe(true);
    unread.clear();
    observeView(finished);
    expect(unread.size).toBe(0);
  });

  it('does not report a completed execution without a result', () => {
    expect(outcomeLabel(session('s', '1', { last_result: null }))).toBeNull();
  });

  it('does not mark a branch switch or internal compaction as a new unread result', () => {
    const active = session('s', '1', { active_turn_id: 'r' });
    putSession(active);
    const finished = {
      ...active,
      active_turn_id: null,
      last_result: { kind: 'stopped' as const, reason: 'end_turn' as const },
    };
    observeView({ ...finished, selected_branch_id: 'other' });
    expect(unread.size).toBe(0);
    putSession({
      ...active,
      current_step: { id: 'summary', body: { kind: 'summary', phase: 'running' } },
    });
    observeView(finished);
    expect(unread.size).toBe(0);
  });

  it('counts descendants without changing a parent execution state or activity time', () => {
    const root = session('root', '1');
    const child = session('child', '9', { parent_id: 'root', root_id: 'root', active_turn_id: 'r' });
    for (const s of [
      root,
      child,
      session('grandchild', '8', { parent_id: 'child', root_id: 'root' }),
      session('archived', '9', { parent_id: 'root', root_id: 'root', archived: true }),
      session('other-root', '1'),
    ])
      putSession(s);
    const members = sessionChildren('root');
    expect(members).toEqual(['child']);
    expect(sessionChildren('child')).toEqual(['grandchild']);
    expect(sessionDescendantCounts().get('root')).toEqual({ total: 2, running: 1 });
    expect(sessionDescendantCounts().get('child')).toEqual({ total: 1, running: 0 });
    expect(root.active_turn_id).toBeNull();
    expect(root.updated_at).toBe('1');

    putSession({ ...child, active_turn_id: null, stopping: true });
    projects.publish();
    expect(sessionChildren('root')).toBe(members);
    expect(sessionDescendantCounts().get('root')).toEqual({ total: 2, running: 1 });

    putSession({ ...child, archived: true, revision: '1' });
    expect(sessionDescendantCounts().has('root')).toBe(false);

    putSession({ ...child, revision: '2' });
    facts.apply({ kind: 'session_deleted', session_id: 'grandchild' });
    expect(sessionDescendantCounts().get('root')).toEqual({ total: 1, running: 1 });
    expect(sessionDescendantCounts().has('child')).toBe(false);
    facts.resetInstance();
    expect(sessionDescendantCounts().size).toBe(0);
  });

  it('counts deeply nested sessions without using the JavaScript call stack', () => {
    const depth = 10_000;
    putSession(session('0', '1'));
    for (let i = 1; i <= depth; i++)
      putSession(session(String(i), '1', { parent_id: String(i - 1), root_id: '0' }));
    expect(sessionDescendantCounts().get('0')).toEqual({ total: depth, running: 0 });
  });

  it('preserves project registry order regardless of session activity or the opened project', async () => {
    const other = { id: 'q', directory: '/a/project', name: null, archived: false };
    projectRegistry.set(project.id, project);
    projectRegistry.set(other.id, other);
    const expected = ['p', 'q'];
    try {
      expect(ui.projects.map((p) => p.id)).toEqual(expected);
      const root = session('root', '1');
      putSession(root);
      const q = session('qroot', '2', { project_id: 'q' });
      putSession(q);
      expect(ui.projects.map((p) => p.id)).toEqual(expected);
      const child = session('child', '3', { parent_id: 'root', root_id: 'root' });
      putSession(child);
      expect(ui.projects.map((p) => p.id)).toEqual(expected);
      putSession({ ...child, archived: true });
      ui.opened = await visitSession(q.id, other);
      expect(ui.projects.map((p) => p.id)).toEqual(expected);
    } finally {
      ui.opened = null;
      sessionViews.delete('qroot');
      projectRegistry.delete(project.id);
      projectRegistry.delete(other.id);
    }
  });

  it('keeps existing project positions on updates and appends newly received projects', () => {
    const other = { id: 'q', directory: '/a/project', name: null, archived: false };
    projectRegistry.set(project.id, project);
    try {
      projectRegistry.set(other.id, other);
      expect(ui.projects.map((p) => p.id)).toEqual(['p', 'q']);
      projectRegistry.set(project.id, { ...project, name: 'Renamed' });
      expect(ui.projects.map((p) => p.id)).toEqual(['p', 'q']);
      projectRegistry.set(project.id, { ...project, archived: true });
      expect(ui.projects.map((p) => p.id)).toEqual(['q']);
      projectRegistry.set(project.id, project);
      expect(ui.projects.map((p) => p.id)).toEqual(['p', 'q']);
    } finally {
      projectRegistry.delete(project.id);
      projectRegistry.delete(other.id);
    }
  });

  it('restores project order without undoing metadata updates or losing newly received projects', () => {
    const other = { ...project, id: 'q', directory: '/a/project' };
    const added = { ...project, id: 'r', directory: '/new/project' };
    projectRegistry.set(project.id, project);
    projectRegistry.set(other.id, other);
    const previous = [...projectRegistry.keys()];
    try {
      orderProjects(['q', 'p']);
      expect(ui.projects.map((p) => p.id)).toEqual(['q', 'p']);
      const renamed = { ...project, name: 'Renamed while saving' };
      projectRegistry.set(project.id, renamed);
      projectRegistry.set(added.id, added);
      orderProjects(previous);
      expect(ui.projects.map((p) => p.id)).toEqual(['p', 'q', 'r']);
      expect(projectRegistry.get(project.id)).toBe(renamed);
      projectRegistry.delete(other.id);
      orderProjects(previous);
      expect(ui.projects.map((p) => p.id)).toEqual(['p', 'r']);
    } finally {
      projectRegistry.clear();
    }
  });

  it('retains the selected item outside the initial recent window', () => {
    const ids = Array.from({ length: 12 }, (_, n) => String(n));
    expect(visibleSessionIds(ids, 8, '11')).toEqual([...ids.slice(0, 8), '11']);
    expect(visibleSessionIds(ids, 8, 'missing')).toEqual(ids.slice(0, 8));
  });

  it('retains focus only in the list that owns the focused row', () => {
    const ids = Array.from({ length: 12 }, (_, n) => String(n));
    const active = { closest: () => ({ dataset: { session: '11' } }) };
    const ownList = { contains: (node: unknown) => node === active } as HTMLElement;
    const otherList = { contains: () => false } as unknown as HTMLElement;
    vi.stubGlobal('document', { activeElement: active });
    expect(visibleSessionIds(ids, 6, null, ownList)).toEqual([...ids.slice(0, 6), '11']);
    expect(visibleSessionIds(ids, 6, null, otherList)).toEqual(ids.slice(0, 6));
    expect(visibleSessionIds(ids, 6, '10', otherList)).toEqual([...ids.slice(0, 6), '10']);
  });

  it('labels compaction only while the session has an active execution', () => {
    const view = session('compacting', '', {
      active_turn_id: 'active',
      current_step: {
        id: 'summary',
        body: { kind: 'summary', phase: 'running' },
      },
    });
    expect(phaseLabel(view)).toBe('正在压缩');
    expect(phaseLabel({ ...view, active_turn_id: null })).not.toBe('正在压缩');
    expect(phaseLabel({ ...view, stopping: true })).toBe('正在停止');
  });

  it('orders roots by activity with stable ID ties, not insertion or creation order', () => {
    const oldest = session('old', '2026-10-20T00:00:00.000000000Z', {
      created_at: '2026-10-19T00:00:00.000000000Z',
    });
    const newest = session('b', '2026-10-22T00:00:00.000000000Z');
    const tied = session('a', newest.updated_at);
    for (const s of [oldest, newest, tied]) putSession(s);
    expect(order()).toEqual(['a', 'b', 'old']);
    facts.putSession({ ...oldest, updated_at: '2026-10-23T00:00:00.000000000Z' });
    expect(order()).toEqual(['old', 'a', 'b']);
  });

  it('restores the same order from a differently ordered project snapshot', () => {
    const old = session('old', '2026-10-20T00:00:00.000000000Z');
    const recent = session('recent', '2026-10-22T00:00:00.000000000Z');
    putSession(old);
    putSession(recent);
    const expected = order();
    facts.resetInstance();
    facts.installMetadata({
      scope: { kind: 'project', project_id: project.id },
      projects: [project],
      sessions: [recent, old],
      branches: [],
    });
    expect(order()).toEqual(expected);
    expect(order()).toEqual(['recent', 'old']);
  });

  it('uses fixed-width UTC timestamps for chronological ordering', () => {
    const old = session('whole', '2026-10-22T00:00:00.000000000Z');
    const recent = session('fraction', '2026-10-22T00:00:00.123000000Z');
    const archived = session('archived', recent.updated_at, { archived: true });
    const child = session('child', recent.updated_at, { parent_id: old.id, root_id: old.id });
    const other = session('other', recent.updated_at, { project_id: 'elsewhere' });
    for (const s of [old, recent, archived, child, other]) putSession(s);
    expect(order()).toEqual(['fraction', 'whole']);
  });
});

describe('single canonical session state', () => {
  it('shares the project draft across layouts and keeps the same view on creation', async () => {
    const saved = new Map<string, string>();
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => saved.get(key) ?? null,
      setItem: (key: string, value: string) => saved.set(key, value),
      removeItem: (key: string) => saved.delete(key),
    });
    const project = { id: 'preview-project', directory: '/tmp/preview', name: null, archived: false };
    const draft = await visitProject(project);
    ui.opened = draft;
    ui.surface = { kind: 'board', preview: { kind: 'project', id: project.id } };
    draft.setComposer('message', 'shared draft');
    const workspace = draft.workspace;
    expect(previewView()).toBe(await visitProject(project));
    expect(previewView()?.composer.message).toBe('shared draft');
    expect(paneShows('preview', draft)).toBe(true);
    expect(paneShows('primary', draft)).toBe(true);
    expect(previewSessionId()).toBeNull();
    expect(sessionWatched(project.id)).toBe(false);
    const request = {
      session_id: 'preview-session',
      project_id: project.id,
      model: 'fixture/model',
      input_item_id: 'first',
      input: messageInput('first input', []),
    };
    await saveStart(draft, request);
    await finishStart(draft, request);
    ui.surface = { kind: 'board', preview: { kind: 'session', id: 'preview-session' } };
    expect(previewView()).toBe(draft);
    expect(previewView()?.workspace).toBe(workspace);
    expect(paneShows('preview', draft)).toBe(true);
    expect(sessionWatched('preview-session')).toBe(true);
    ui.surface = { kind: 'board', preview: { kind: 'closed' } };
    expect(paneShows('preview', draft)).toBe(false);
    ui.opened = null;
    ui.surface = { kind: 'session' };
    projectViews.delete(project.id);
    sessionViews.delete('preview-session');
  });

  it('projects navigation and selected view from the same session facts', async () => {
    const session: Session = {
      id: 's',
      project_id: 'p',
      workspace_id: 'p',
      parent_id: null,
      root_id: 's',
      selected_branch_id: 'b',
      name: 'root',
      title: null,
      model: 'p/m',
      profile: 'default',
      archived: false,
      revision: '0',
      origin: null,
      created_at: '',
      updated_at: '',
      active_turn_id: null,
      active_started_at: null,
      last_result: null,
      queued: 0,
      dispatch_enabled: false,
      bot_enabled: null,
      stopping: false,
      usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
      current_step: null,
      child_count: 0,
    };
    const project = { id: 'p', directory: '/tmp/project', name: null, archived: false };
    projectRegistry.set('p', project);
    putSession(session);
    ui.opened = await visitSession('s', project);
    expect(openedProject()).toBe(project);
    expect(openedSession()).toBe(session);
    expect(sessionsFor(project)).toEqual([{ id: 's', title: '新会话' }]);
    putSession({ ...session, title: 'updated' });
    expect(openedSession()?.title).toBe('updated');
    expect(sessionsFor(project)[0].title).toBe('updated');
    putSession({ ...session, archived: true });
    expect(sessionsFor(project)).toEqual([]);
    facts.installMetadata({
      scope: { kind: 'project', project_id: project.id },
      projects: [project],
      sessions: [],
      branches: [],
    });
    facts.apply({ kind: 'session_deleted', session_id: 's' });
    expect(openedSession()).toBeNull();
    ui.opened = null;
    expect(openedProject()).toBeNull();
    facts.resetInstance();
    projectRegistry.clear();
    sessionViews.clear();
    ui.surface = { kind: 'session' };
  });
});
