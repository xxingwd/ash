import { visitSession } from './session-view';
import { afterEach, describe, expect, it } from 'vitest';
import { forgetReadings, readingFor } from './pane-state';
import { paneShows, ui } from './store';
import { filterAgents } from './board';
import { agentStatus } from './agent-status';
import { boardStatus } from './pane-state';
import type { Session } from './protocol';

function session(id: string, extra: Partial<Session> = {}): Session {
  return {
    id,
    project_id: 'p',
    parent_id: null,
    root_id: id,
    selected_branch_id: 'b',
    name: 'root',
    title: id,
    model: 'p/m',
    profile: null,
    archived: false,
    revision: '1',
    origin: null,
    created_at: '2026-10-16T00:00:00.000000000Z',
    updated_at: '2026-10-16T00:00:00.000000000Z',
    active_message_id: null,
    last_result: null,
    queued: 0,
    dispatch_enabled: false,
    stopping: false,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    current_step: null,
    ...extra,
  };
}

describe('pane reading', () => {
  afterEach(() => {
    forgetReadings('s');
  });
  it('keeps scroll and expansion independent for one session opened twice', () => {
    const primary = readingFor('primary', 's');
    const preview = readingFor('preview', 's');
    primary.scrollTop = 12;
    primary.following = false;
    primary.expanded.add('tool');
    preview.scrollTop = 40;
    expect(readingFor('primary', 's')).toBe(primary);
    expect(preview.following).toBe(true);
    expect(preview.expanded.has('tool')).toBe(false);
    expect(primary.scrollTop).toBe(12);
  });
  it('keeps a slow response on the pane that started it', () => {
    const project = { id: 'p', directory: '/project', name: null, archived: false };
    ui.surface = { kind: 'board', preview: { kind: 'session', id: 'b' } };
    expect(paneShows('preview', visitSession('a', project))).toBe(false);
    ui.surface = { kind: 'board', preview: { kind: 'session', id: 'a' } };
    expect(paneShows('preview', visitSession('a', project))).toBe(true);
    ui.surface = { kind: 'board', preview: { kind: 'missing', id: 'a' } };
    expect(paneShows('preview', visitSession('a', project))).toBe(false);
    ui.surface = { kind: 'session' };
  });
});

describe('board agents', () => {
  it('hides child Agents unless the board filter enables them', () => {
    const root = session('root');
    const child = session('child', {
      parent_id: 'root',
      root_id: 'root',
      created_at: '2026-10-16T00:00:01.000000000Z',
    });
    const filters = { projectId: null, query: '', status: 'all' as const, showChildren: false };
    expect(filterAgents([root, child], filters)).toEqual(['root']);
    expect(filterAgents([root, child], { ...filters, showChildren: true })).toEqual(['root', 'child']);
  });

  it.each(['Wait Agent', 'wait agent', 'wait_agent'])(
    'finds a tool step by its display name or identifier: %s',
    (query) => {
      const waiting = session('waiting', {
        current_step: {
          id: 'wait',
          body: {
            kind: 'tool',
            name: 'wait_agent',
            call_id: 'call',
            progress: { kind: 'running', input: {} },
          },
        },
      });
      expect(filterAgents([waiting], { projectId: null, query, status: 'all', showChildren: false })).toEqual(
        ['waiting'],
      );
    },
  );
  it('finds attention even while the agent is executing wait_agent', () => {
    const waiting = session('waiting', {
      active_message_id: 'run',
      current_step: {
        id: 'wait',
        body: {
          kind: 'tool',
          name: 'send_message',
          call_id: 'call',
          progress: { kind: 'running', input: { reply_mode: 'sync' } },
        },
      },
    });
    expect(agentStatus(waiting)).toBe('attention');
    expect(
      filterAgents([waiting], { projectId: null, query: '', status: 'attention', showChildren: false }),
    ).toEqual(['waiting']);
  });
  it('clears attention when the sync request completes or the execution ends', () => {
    const waiting = session('waiting', {
      active_message_id: 'run',
      current_step: {
        id: 'wait',
        body: {
          kind: 'tool',
          name: 'send_message',
          call_id: 'call',
          progress: {
            kind: 'finished',
            input: {},
            result: { kind: 'ok', text: '', attachments: [], messages: [] },
          },
        },
      },
    });
    expect(agentStatus(waiting)).toBe('running');
    expect(agentStatus({ ...waiting, active_message_id: null })).toBe('idle');
  });
  it('rejects invalid persisted status values', () => {
    expect(boardStatus('toString')).toBe('all');
    expect(boardStatus(null)).toBe('all');
    expect(boardStatus('attention')).toBe('attention');
  });
  it('shows only matching cards without adding parents or archived siblings', () => {
    const root = session('root', { created_at: '2026-10-16T00:00:03.000000000Z' });
    const child = session('child', {
      parent_id: 'root',
      root_id: 'root',
      created_at: '2026-10-16T00:00:01.000000000Z',
      name: 'match',
    });
    const sibling = session('sibling', { parent_id: 'root', root_id: 'root' });
    const archived = session('archived', {
      parent_id: 'root',
      root_id: 'root',
      archived: true,
      name: 'match',
    });
    expect(
      filterAgents([root, sibling, archived, child], {
        projectId: null,
        query: 'MATCH',
        status: 'all',
        showChildren: true,
      }),
    ).toEqual(['child']);
  });
  it('keeps creation order when a child starts running and finds its current step', () => {
    const rootA = session('a', { created_at: '2026-10-16T00:00:01.000000000Z', title: 'Alpha' });
    const rootB = session('b', { created_at: '2026-10-16T00:00:02.000000000Z', title: 'Beta' });
    const child = session('c', {
      parent_id: 'b',
      root_id: 'b',
      name: 'worker',
      created_at: '2026-10-16T00:00:03.000000000Z',
      current_step: { id: 'text', body: { kind: 'text', text: '找到了登录' } },
    });
    const filters = { projectId: null, query: '登录', status: 'all' as const, showChildren: true };
    expect(filterAgents([child, rootB, rootA], filters)).toEqual(['c']);
    child.active_message_id = 'run';
    expect(filterAgents([rootA, child, rootB], { ...filters, query: '' })).toEqual(['a', 'b', 'c']);
  });
});
