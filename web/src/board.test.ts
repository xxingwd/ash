import 'fake-indexeddb/auto';
import { openDB } from 'idb';
import { visitSession, sessionViews, projectViews } from './session-view';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { forgetReadings, readingFor } from './pane-state';
import { paneShows, ui } from './store';
import { boardCardStatus, filterAgents } from './board';
import { agentStatus } from './agent-status';
import { boardStatus } from './pane-state';
import type { Session } from './protocol';

beforeEach(() => {
  vi.stubGlobal('localStorage', { getItem: () => null, removeItem: vi.fn() });
});
afterEach(() => vi.unstubAllGlobals());

function session(id: string, extra: Partial<Session> = {}): Session {
  return {
    id,
    project_id: 'p',
    workspace_id: 'p',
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
  };
}

describe('pane reading', () => {
  afterEach(async () => {
    const db = await openDB('ash-recovery', 1, {
      upgrade(database) {
        database.createObjectStore('recovery');
      },
    });
    await db.clear('recovery');
    db.close();
    sessionViews.clear();
    projectViews.clear();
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
  it('keeps a slow response on the pane that started it', async () => {
    const project = { id: 'p', directory: '/project', name: null, archived: false };
    ui.surface = { kind: 'board', preview: { kind: 'session', id: 'b' } };
    expect(paneShows('preview', await visitSession('a', project))).toBe(false);
    ui.surface = { kind: 'board', preview: { kind: 'session', id: 'a' } };
    expect(paneShows('preview', await visitSession('a', project))).toBe(true);
    ui.surface = { kind: 'board', preview: { kind: 'missing', id: 'a' } };
    expect(paneShows('preview', await visitSession('a', project))).toBe(false);
    ui.surface = { kind: 'session' };
  });
});

describe('board card status', () => {
  it.each([
    [null, 'idle', '空闲', 'queue'],
    [{ kind: 'stopped', reason: 'end_turn' }, 'completed', '已完成', 'check'],
    [{ kind: 'stopped', reason: 'tool_use' }, 'completed', '已完成', 'check'],
    [{ kind: 'stopped', reason: 'max_tokens' }, 'limited', '达到上限', 'alert'],
    [{ kind: 'truncated' }, 'limited', '达到上限', 'alert'],
    [{ kind: 'failed', error: 'error' }, 'failed', '执行失败', 'alert'],
    [{ kind: 'cancelled' }, 'cancelled', '已取消', 'stop'],
    [{ kind: 'interrupted' }, 'interrupted', '已中断', 'alert'],
    [{ kind: 'yielded' }, 'yielded', '已让出', 'workflow'],
    [{ kind: 'stopped', reason: 'other' }, 'completed', '已完成', 'check'],
  ] as const)('maps inactive result %j', (last_result, kind, label, icon) => {
    expect(boardCardStatus(session('s', { last_result }))).toEqual({ kind, label, icon });
  });

  it('prioritizes stopping and active execution over the last result', () => {
    const active = session('s', {
      active_turn_id: 'run',
      last_result: { kind: 'failed', error: 'previous' },
      current_step: {
        id: 'wait',
        body: { kind: 'tool', name: 'wait_agent', phase: 'running', waiting_for_agent: true },
      },
    });
    expect(boardCardStatus(active)).toEqual({ kind: 'waiting', label: '等待中', icon: 'workflow' });
    expect(boardCardStatus({ ...active, stopping: true })).toEqual({
      kind: 'stopping',
      label: '正在停止',
      icon: 'stop',
    });
    expect(boardCardStatus({ ...active, current_step: null })).toEqual({
      kind: 'running',
      label: '运行中',
      icon: 'refresh',
    });
    expect(boardCardStatus({ ...active, active_turn_id: null }).kind).toBe('failed');
    expect(boardCardStatus({ ...active, active_turn_id: null, stopping: true }).kind).toBe('stopping');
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
    expect(filterAgents([root, child], { ...filters, showChildren: true })).toEqual(['child', 'root']);
  });

  it.each(['Send Message', 'send message', 'send_message'])(
    'finds a tool step by its display name or identifier: %s',
    (query) => {
      const waiting = session('waiting', {
        current_step: {
          id: 'wait',
          body: {
            kind: 'tool',
            name: 'send_message',
            phase: 'running',
            waiting_for_agent: true,
          },
        },
      });
      expect(filterAgents([waiting], { projectId: null, query, status: 'all', showChildren: false })).toEqual(
        ['waiting'],
      );
    },
  );
  it('finds attention during an explicit synchronous agent wait', () => {
    const waiting = session('waiting', {
      active_turn_id: 'run',
      current_step: {
        id: 'wait',
        body: {
          kind: 'tool',
          name: 'send_message',
          phase: 'running',
          waiting_for_agent: true,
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
      active_turn_id: 'run',
      current_step: {
        id: 'wait',
        body: {
          kind: 'tool',
          name: 'send_message',
          phase: 'finished',
          waiting_for_agent: false,
        },
      },
    });
    expect(agentStatus(waiting)).toBe('running');
    expect(agentStatus({ ...waiting, active_turn_id: null })).toBe('idle');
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
  it('prioritizes a running child and finds its current step', () => {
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
    child.active_turn_id = 'run';
    expect(filterAgents([rootA, child, rootB], { ...filters, query: '' })).toEqual(['c', 'a', 'b']);
  });
});
