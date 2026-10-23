import { afterEach, describe, expect, it } from 'vitest';
import { forgetReadings, readingFor } from './pane-state';
import { paneShows, ui } from './store';
import { groupAgents } from './board';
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
    created_at: id,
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
    ui.surface = { kind: 'board', preview: { kind: 'session', id: 'b' } };
    expect(paneShows('preview', 'a')).toBe(false);
    ui.surface = { kind: 'board', preview: { kind: 'session', id: 'a' } };
    expect(paneShows('preview', 'a')).toBe(true);
    ui.surface = { kind: 'board', preview: { kind: 'missing', id: 'a' } };
    expect(paneShows('preview', 'a')).toBe(false);
    ui.surface = { kind: 'session' };
  });
});

describe('agent groups', () => {
  it('finds attention even while the agent is executing wait_agent', () => {
    const waiting = session('waiting', {
      active_message_id: 'run',
      current_step: {
        id: 'wait',
        body: { kind: 'tool', name: 'wait_agent', call_id: 'call', progress: { kind: 'running', input: {} } },
      },
    });
    expect(agentStatus(waiting)).toBe('attention');
    expect(groupAgents([waiting], { projectId: null, query: '', status: 'attention' })).toEqual([
      { rootId: 'waiting', sessionIds: ['waiting'] },
    ]);
  });
  it('clears attention when wait_agent completes or the execution ends', () => {
    const waiting = session('waiting', {
      active_message_id: 'run',
      current_step: {
        id: 'wait',
        body: {
          kind: 'tool',
          name: 'wait_agent',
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
  it('keeps parent first and excludes archived and unmatched siblings', () => {
    const root = session('root', { created_at: '3' });
    const child = session('child', { parent_id: 'root', root_id: 'root', created_at: '1', name: 'match' });
    const sibling = session('sibling', { parent_id: 'root', root_id: 'root' });
    const archived = session('archived', {
      parent_id: 'root',
      root_id: 'root',
      archived: true,
      name: 'match',
    });
    expect(
      groupAgents([root, sibling, archived, child], { projectId: null, query: 'MATCH', status: 'all' }),
    ).toEqual([{ rootId: 'root', sessionIds: ['root', 'child'] }]);
  });
  it('keeps root order when a child starts running and shows the parent for a child hit', () => {
    const rootA = session('a', { created_at: '1', title: 'Alpha' });
    const rootB = session('b', { created_at: '2', title: 'Beta' });
    const child = session('c', {
      parent_id: 'b',
      root_id: 'b',
      name: 'worker',
      created_at: '3',
      current_step: { id: 'text', body: { kind: 'text', text: '找到了登录' } },
    });
    const filters = { projectId: null, query: '登录', status: 'all' as const };
    const grouped = groupAgents([child, rootB, rootA], filters);
    expect(grouped.map((group) => group.rootId)).toEqual(['b']);
    expect(grouped[0].sessionIds).toEqual(['b', 'c']);
    child.active_message_id = 'run';
    expect(
      groupAgents([rootA, child, rootB], { ...filters, query: '' }).map((group) => group.rootId),
    ).toEqual(['a', 'b']);
  });
});
