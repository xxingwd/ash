import { describe, it, expect } from 'vitest';
import { facts, openedProject, openedSession, projectRegistry, sessionsFor, ui } from './store';
import { visitSession, sessionViews } from './session-view';
import type { Session } from './protocol';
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
