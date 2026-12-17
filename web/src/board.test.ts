import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { forgetReadings, readingFor } from './pane-state';
import { boardCardStatus, filterAgents } from './board';
import { boardStatus } from './pane-state';
import type { SessionSummary } from './session-wire';

beforeEach(() => {
  vi.stubGlobal('localStorage', { getItem: () => null, removeItem: vi.fn() });
});
afterEach(() => vi.unstubAllGlobals());

function session(id: string, extra: Partial<SessionSummary> = {}): SessionSummary {
  return {
    id,
    project_id: 'p',
    parent_id: null,
    root_id: id,
    selected_branch_id: 'b',
    name: 'root',
    title: id,
    model: 'p/m',
    archived: false,
    created_at: '2026-10-16T00:00:00.000000000Z',
    updated_at: '2026-10-16T00:00:00.000000000Z',
    status: 'idle',
    active_started_at: null,
    last_result: null,
    queued: 0,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    current_step: null,
    child_count: 0,
    ...extra,
  };
}

describe('pane reading', () => {
  afterEach(() => forgetReadings('s'));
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
});
describe('board card status', () => {
  it.each([
    [null, 'idle', '空闲', 'queue'],
    [{ kind: 'stopped', reason: { kind: 'end_turn' } }, 'completed', '已完成', 'check'],
    [{ kind: 'stopped', reason: { kind: 'max_tokens' } }, 'limited', '达到上限', 'alert'],
    [{ kind: 'failed', text: 'error', truncated: false }, 'failed', '执行失败', 'alert'],
    [{ kind: 'cancelled' }, 'cancelled', '已取消', 'stop'],
  ] as const)('maps inactive result %j', (last_result, kind, label, icon) => {
    expect(boardCardStatus(session('s', { last_result }))).toEqual({ kind, label, icon });
  });

  it('prioritizes stopping and active execution over the last result', () => {
    const active = session('s', {
      status: 'running',
      last_result: { kind: 'failed', text: 'previous', truncated: false },
      current_step: {
        id: 'wait',
        body: { kind: 'tool', name: 'wait_agent', phase: 'running', waiting_for_agent: true },
      },
    });
    expect(boardCardStatus(active)).toEqual({ kind: 'waiting', label: '等待中', icon: 'workflow' });
    expect(boardCardStatus({ ...active, status: 'stopping' })).toEqual({
      kind: 'stopping',
      label: '正在停止',
      icon: 'stop',
    });
    expect(boardCardStatus({ ...active, current_step: null })).toEqual({
      kind: 'running',
      label: '运行中',
      icon: 'refresh',
    });
    expect(boardCardStatus({ ...active, status: 'idle' }).kind).toBe('failed');
    expect(boardCardStatus({ ...active, status: 'stopping' }).kind).toBe('stopping');
  });
});

describe('board agents', () => {
  const filteredIds = (...args: Parameters<typeof filterAgents>) =>
    filterAgents(...args).map((row) => row.id);
  it('shows ordinary children only when the board filter is enabled', () => {
    const root = session('root');
    const child = session('child', {
      parent_id: 'root',
      root_id: 'root',
      created_at: '2026-10-16T00:00:01.000000000Z',
    });
    const filters = { projectId: null, query: '', status: 'all' as const, showChildren: false };
    expect(filteredIds([root, child], filters)).toEqual(['root']);
    expect(new Set(filteredIds([root, child], { ...filters, showChildren: true }))).toEqual(
      new Set(['root', 'child']),
    );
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
      expect(filteredIds([waiting], { projectId: null, query, status: 'all', showChildren: false })).toEqual([
        'waiting',
      ]);
    },
  );
  it('finds attention during an explicit synchronous agent wait', () => {
    const waiting = session('waiting', {
      status: 'running',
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
    expect(
      filteredIds([waiting], { projectId: null, query: '', status: 'attention', showChildren: false }),
    ).toEqual(['waiting']);
  });
  it('clears attention when the sync request completes or the execution ends', () => {
    const waiting = session('waiting', {
      status: 'running',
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
    expect(boardCardStatus(waiting).kind).toBe('running');
    expect(boardCardStatus({ ...waiting, status: 'idle' }).kind).toBe('idle');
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
    const matchingRoot = session('matching-root', { name: 'match' });
    const sibling = session('sibling', { parent_id: 'root', root_id: 'root' });
    const archived = session('archived', {
      parent_id: 'root',
      root_id: 'root',
      archived: true,
      name: 'match',
    });
    expect(
      filteredIds([root, sibling, archived, child, matchingRoot], {
        projectId: null,
        query: 'MATCH',
        status: 'all',
        showChildren: true,
      }),
    ).toEqual(['child', 'matching-root']);
  });
  it('prioritizes a running root and finds its current step', () => {
    const rootA = session('a', { created_at: '2026-10-16T00:00:01.000000000Z', title: 'Alpha' });
    const rootB = session('b', { created_at: '2026-10-16T00:00:02.000000000Z', title: 'Beta' });
    const worker = session('c', {
      name: 'worker',
      created_at: '2026-10-16T00:00:03.000000000Z',
      current_step: { id: 'text', body: { kind: 'text', text: '找到了登录' } },
    });
    const filters = { projectId: null, query: '登录', status: 'all' as const, showChildren: true };
    expect(filteredIds([worker, rootB, rootA], filters)).toEqual(['c']);
    worker.status = 'running';
    expect(filteredIds([rootA, worker, rootB], { ...filters, query: '' })).toEqual(['c', 'a', 'b']);
  });
});
