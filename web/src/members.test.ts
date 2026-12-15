import { createComputed, createRoot } from 'solid-js';
import { expect, it, vi } from 'vite-plus/test';
import { memberTree } from './members';
import { createSessionState } from './session-state';
import type { SessionSummary, SessionSnapshot } from './session-wire';

vi.mock('solid-js', () => vi.importActual('solid-js/dist/solid.js'));

const date = '2026-12-07T00:00:00Z';
function member(id: string, parent_id: string | null, created_at = date, root_id = 'root'): SessionSummary {
  return {
    id,
    root_id,
    parent_id,
    created_at,
    project_id: 'project',
    selected_branch_id: `${id}-branch`,
    name: id,
    title: null,
    model: 'fixture/model',
    archived: false,
    updated_at: created_at,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    queued: 0,
    child_count: 0,
    current_step: null,
    status: 'idle',
    active_started_at: null,
    last_result: null,
  };
}
const root = member('root', null);
const ancestor = member('ancestor', 'root');
const target = member('target', 'ancestor');
const sibling = member('sibling', 'ancestor');
const child = member('child', 'target');

it('builds the authorized tree from the selected member through root, siblings and children', () => {
  const later = member('a-later', 'ancestor', '2026-12-07T00:00:01Z');
  const other = member('other', null, date, 'other');
  const tree = memberTree(target, [other, later, child, sibling, ancestor, root]);
  expect(tree.roots).toEqual(['root']);
  expect(tree.children.get('root')).toEqual(['ancestor']);
  expect(tree.children.get('ancestor')).toEqual(['sibling', 'target', 'a-later']);
  expect(tree.children.get('target')).toEqual(['child']);
  expect(tree.byId.has('other')).toBe(false);
  expect(tree.byId.get('target')).toBe(target);
});

it('replaces the whole member set with the same batch as a summary update without rekeying the transcript', () => {
  const session = createSessionState({ session_id: target.id, branch_id: target.selected_branch_id });
  const snapshot: SessionSnapshot = {
    watch_id: 'detail',
    seq: '0',
    live_items: [],
    state: {
      session: target,
      revision: '7',
      members: [root, ancestor, sibling],
      tasks: [],
      history_head: null,
      tail_closed: true,
      queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
      execution_id: null,
      held_input_ids: [],
      retry: null,
    },
  };
  const watch = session.installSnapshot(snapshot);
  const item = { id: 'context', kind: 'context', position: '1', text: 'already visible' } as const;
  expect(watch.apply({ watch_id: 'detail', seq: '1', events: [{ type: 'context.added', item }] })).toBe(
    'applied',
  );
  const rows = session.rows();
  createRoot((dispose) => {
    try {
      const frames: unknown[] = [];
      createComputed(() =>
        frames.push([session.state()?.session.title, session.state()?.members.map(({ id }) => id)]),
      );
      expect(
        watch.apply({
          watch_id: 'detail',
          seq: '2',
          events: [
            { type: 'members.updated', members: [root, ancestor, child] },
            { type: 'session.updated', session: { ...target, title: 'Current session' }, revision: '8' },
          ],
        }),
      ).toBe('applied');
      expect(frames).toEqual([
        [null, ['root', 'ancestor', 'sibling']],
        ['Current session', ['root', 'ancestor', 'child']],
      ]);
      expect(session.rows()).toBe(rows);
      expect(session.rows()[0].value()).toEqual({ kind: 'committed', item });
      session.installSnapshot({
        ...snapshot,
        watch_id: 'replacement',
        state: { ...snapshot.state, history_head: '1', members: [root, ancestor] },
      });
      expect(
        watch.apply({
          watch_id: 'detail',
          seq: '3',
          events: [{ type: 'members.updated', members: [sibling] }],
        }),
      ).toBe('ignored');
      expect(session.state()?.members.map(({ id }) => id)).toEqual(['root', 'ancestor']);
    } finally {
      dispose();
    }
  });
});
