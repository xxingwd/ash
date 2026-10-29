import { afterEach, describe, it, expect } from 'vitest';
import { facts, openedProject, openedSession, phaseLabel, projectRegistry, sessionsFor, ui } from './store';
import { visitSession, sessionViews } from './session-view';
import type { Session } from './protocol';
describe('session activity ordering', () => {
  const project = { id: 'p', directory: '/tmp/project', name: null, archived: false };
  const session = (id: string, updated_at: string, extra: Partial<Session> = {}): Session => ({
    id,
    project_id: project.id,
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
    active_message_id: null,
    last_result: null,
    queued: 0,
    dispatch_enabled: false,
    stopping: false,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    current_step: null,
    ...extra,
  });
  const order = () => sessionsFor(project).map((s) => s.id);
  afterEach(() => facts.sessions.clear());

  it('labels compaction only while the session has an active execution', () => {
    const view = session('compacting', '', {
      active_message_id: 'active',
      current_step: {
        id: 'summary',
        body: { kind: 'summary', progress: { kind: 'running', started_at: '' } },
      },
    });
    expect(phaseLabel(view)).toBe('正在压缩');
    expect(phaseLabel({ ...view, active_message_id: null })).not.toBe('正在压缩');
    expect(phaseLabel({ ...view, stopping: true })).toBe('正在停止');
  });

  it('orders roots by activity with stable ID ties, not insertion or creation order', () => {
    const oldest = session('old', '2026-10-20T00:00:00.000000000Z', {
      created_at: '2026-10-19T00:00:00.000000000Z',
    });
    const newest = session('b', '2026-10-22T00:00:00.000000000Z');
    const tied = session('a', newest.updated_at);
    for (const s of [oldest, newest, tied]) facts.sessions.set(s.id, s);
    expect(order()).toEqual(['a', 'b', 'old']);
    facts.apply({ kind: 'session', view: { ...oldest, updated_at: '2026-10-23T00:00:00.000000000Z' } });
    expect(order()).toEqual(['old', 'a', 'b']);
  });

  it('restores the same order from a differently ordered project snapshot', () => {
    const old = session('old', '2026-10-20T00:00:00.000000000Z');
    const recent = session('recent', '2026-10-22T00:00:00.000000000Z');
    facts.sessions.set(old.id, old);
    facts.sessions.set(recent.id, recent);
    const expected = order();
    facts.sessions.clear();
    facts.install({
      scope: { kind: 'project', project_id: project.id },
      projects: [project],
      sessions: [recent, old],
      branches: [],
      messages: [],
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
    for (const s of [old, recent, archived, child, other]) facts.sessions.set(s.id, s);
    expect(order()).toEqual(['fraction', 'whole']);
  });
});

describe('single canonical session state', () => {
  it('projects navigation and selected view from the same session facts', () => {
    const session: Session = {
      id: 's',
      project_id: 'p',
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
      active_message_id: null,
      last_result: null,
      queued: 0,
      dispatch_enabled: false,
      stopping: false,
      usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
      current_step: null,
    };
    const project = { id: 'p', directory: '/tmp/project', name: null, archived: false };
    projectRegistry.set('p', project);
    facts.sessions.set('s', session);
    ui.opened = visitSession('s', project);
    expect(openedProject()).toBe(project);
    expect(openedSession()).toBe(session);
    expect(sessionsFor(project)).toEqual([{ id: 's', title: '新会话' }]);
    facts.sessions.set('s', { ...session, title: 'updated' });
    expect(openedSession()?.title).toBe('updated');
    expect(sessionsFor(project)[0].title).toBe('updated');
    facts.sessions.set('s', { ...session, archived: true });
    expect(sessionsFor(project)).toEqual([]);
    facts.install({
      scope: { kind: 'project', project_id: project.id },
      projects: [project],
      sessions: [],
      messages: [],
      branches: [],
    });
    expect(openedSession()).toBeNull();
    ui.opened = null;
    expect(openedProject()).toBeNull();
    facts.sessions.clear();
    projectRegistry.clear();
    sessionViews.clear();
    ui.surface = { kind: 'session' };
  });
});
