import { expect, it, vi } from 'vite-plus/test';
import { createComputed, createRoot } from 'solid-js';
import { processGroups, processLabels } from './process-groups';
import { createSessionState } from './session-state';
import type { SessionBatch, SessionSnapshot } from './session-wire';

// Match the browser's Solid condition in the offline Node runner.
vi.mock('solid-js', () => vi.importActual('solid-js/dist/solid.js'));

const scope = { session_id: 'session', branch_id: 'branch' };
const date = '2026-12-07T00:00:00Z';
const input = {
  id: 'input',
  source: { kind: 'user' },
  content: [{ kind: 'text', text: 'hello', truncated: false }],
  submission: { original_branch_id: 'branch', original_mode: 'followup', queue_order: '1', created_at: date },
} as const;
const emptyQueue = { paused: false, total: 0, version: '2', next: null, entries: [] } as const;
const summary = {
  id: 'session',
  project_id: 'project',
  parent_id: null,
  root_id: 'session',
  selected_branch_id: 'branch',
  name: 'Fixture',
  title: null,
  model: 'fixture/model',
  archived: false,
  created_at: date,
  updated_at: date,
  usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  queued: 1,
  child_count: 0,
  current_step: null,
  status: 'idle',
  active_started_at: null,
  last_result: null,
} as const;
const snapshot = (state: Partial<SessionSnapshot['state']> = {}, watch_id = '1'): SessionSnapshot => ({
  watch_id,
  seq: '0',
  live_items: [],
  state: {
    session: summary,
    revision: '7',
    members: [],
    tasks: [],
    history_head: null,
    tail_closed: true,
    queue: { ...emptyQueue, total: 1, version: '1', entries: [{ ...input, mode: 'followup' }] },
    execution_id: null,
    held_input_ids: [],
    retry: null,
    ...state,
  },
});
const claim: SessionBatch = {
  watch_id: '1',
  seq: '1',
  events: [
    { type: 'message.added', item: { ...input, kind: 'message', position: '1', break_before: true } },
    { type: 'queue.updated', queue: emptyQueue },
    { type: 'execution.updated', execution_id: '1', held_input_ids: [input.id], retry: null },
    {
      type: 'session.updated',
      session: { ...summary, queued: 0, status: 'running', active_started_at: date },
      revision: '7',
    },
    { type: 'tail.updated', closed: false },
  ],
};

it('publishes a queued input claim atomically and does not apply a duplicate or a sequence gap', () => {
  const session = createSessionState(scope);
  const watch = session.installSnapshot(snapshot());
  createRoot((dispose) => {
    try {
      const frames: unknown[] = [];
      createComputed(() => {
        const state = session.state();
        frames.push([
          session.rows().map((row) => row.id),
          state?.queue.entries.map((item) => item.id),
          state?.history_head,
          state?.execution_id,
          state?.held_input_ids,
          state?.tail_closed,
        ]);
      });
      expect(watch.apply(claim)).toBe('applied');
      expect(watch.apply(claim)).toBe('ignored');
      expect(watch.apply({ watch_id: '1', seq: '3', events: [{ type: 'tail.updated', closed: true }] })).toBe(
        'reopen',
      );
      expect(watch.apply({ watch_id: '1', seq: '2', events: [{ type: 'tail.updated', closed: true }] })).toBe(
        'ignored',
      );
      expect(frames).toEqual([
        [[], ['input'], null, null, [], true],
        [['input'], [], '1', '1', ['input'], false],
      ]);
    } finally {
      dispose();
    }
  });
});

it.each([
  ['followup', { kind: 'scheduled_task', schedule_id: 'schedule', scheduled_at: '1796601600000' }],
  [
    'steer',
    {
      kind: 'agent_finished',
      session_id: 'child',
      execution_id: 'exec',
      result: { kind: 'stopped', reason: 'max_tokens' },
    },
  ],
  [
    'inject',
    { kind: 'agent_finished', session_id: 'child', execution_id: 'exec', result: { kind: 'cancelled' } },
  ],
  [
    'inject',
    { kind: 'agent_finished', session_id: 'child', execution_id: 'exec', result: { kind: 'interrupted' } },
  ],
  [
    'steer',
    {
      kind: 'agent_finished',
      session_id: 'child',
      execution_id: 'exec',
      result: { kind: 'failed', text: 'Model unavailable', truncated: false },
    },
  ],
  ['steer', { kind: 'agent', session_id: 'parent', item_id: 'call' }],
] as const)(
  'preserves the trusted source and %s submission when a queued input enters the transcript',
  (mode, source) => {
    const session = createSessionState(scope);
    const submitted = {
      ...input,
      submission: { ...input.submission, original_mode: mode },
      source,
    } as const;
    const watch = session.installSnapshot(
      snapshot({
        queue: { ...emptyQueue, total: 1, version: '1', entries: [{ ...submitted, mode }] },
      }),
    );
    const queued = session.state()?.queue.entries[0];
    expect(queued?.source).toEqual(source);
    expect(session.rows()).toEqual([]);
    const item = { ...submitted, kind: 'message', position: '1', break_before: true } as const;
    expect(
      watch.apply({ ...claim, events: [{ type: 'message.added', item }, ...claim.events.slice(1)] }),
    ).toBe('applied');
    expect(session.state()?.queue.entries).toEqual([]);
    expect(session.rows()[0].id).toBe(queued?.id);
    expect(session.rows()[0].value()).toEqual({ kind: 'committed', item });
  },
);

it('replaces only the current watch tasks atomically and ignores stale task updates', () => {
  const session = createSessionState(scope);
  const initial = { id: 'task', title: 'Build', phase: 'queued' } as const;
  const removed = { id: 'removed', title: 'Inspect', phase: 'running' } as const;
  const watch = session.installSnapshot(snapshot({ tasks: [initial, removed] }));
  expect(watch.apply(claim)).toBe('applied');
  const rows = session.rows();
  const retained = { ...initial, phase: 'finished' } as const;
  const added = { id: 'added', title: 'Check', phase: 'running' } as const;
  createRoot((dispose) => {
    try {
      const frames: unknown[] = [];
      createComputed(() => {
        const state = session.state();
        frames.push([state?.tasks, state?.tail_closed]);
      });
      expect(
        watch.apply({
          watch_id: '1',
          seq: '2',
          events: [
            { type: 'tasks.updated', tasks: [retained, added] },
            { type: 'tail.updated', closed: true },
          ],
        }),
      ).toBe('applied');
      expect(frames).toEqual([
        [[initial, removed], false],
        [[retained, added], true],
      ]);
      expect(session.rows()).toBe(rows);
      const next = session.installSnapshot(snapshot({ ...session.state()!, tasks: [added] }, '2'));
      expect(
        watch.apply({ watch_id: '1', seq: '3', events: [{ type: 'tasks.updated', tasks: [removed] }] }),
      ).toBe('ignored');
      expect(session.state()?.tasks).toEqual([added]);
      expect(next.apply({ watch_id: '2', seq: '1', events: [{ type: 'tasks.updated', tasks: [] }] })).toBe(
        'applied',
      );
      expect(session.state()?.tasks).toEqual([]);
    } finally {
      dispose();
    }
  });
});

it('replaces held inputs from committed supplements and clears them on finish', () => {
  const session = createSessionState(scope);
  const watch = session.installSnapshot(snapshot({ execution_id: '1', held_input_ids: ['first'] }));
  expect(session.state()?.held_input_ids).toEqual(['first']);
  expect(
    watch.apply({
      watch_id: '1',
      seq: '1',
      events: [
        {
          type: 'execution.updated',
          execution_id: '1',
          held_input_ids: ['first', 'supplement'],
          retry: null,
        },
      ],
    }),
  ).toBe('applied');
  expect(session.state()?.held_input_ids).toEqual(['first', 'supplement']);
  expect(
    watch.apply({
      watch_id: '1',
      seq: '2',
      events: [{ type: 'execution.updated', execution_id: null, held_input_ids: [], retry: null }],
    }),
  ).toBe('applied');
  expect(session.state()?.held_input_ids).toEqual([]);
});

const reply = (text: string) =>
  ({
    kind: 'message',
    id: 'reply',
    position: '4',
    source: { kind: 'assistant' },
    content: [{ kind: 'text', text, truncated: false }],
    submission: null,
  }) as const;

it('appends at UTF-8 byte offsets and completes the same Item row', () => {
  const session = createSessionState(scope);
  const watch = session.installSnapshot(snapshot({ queue: emptyQueue, tail_closed: false }));
  expect(
    watch.apply({
      watch_id: '1',
      seq: '1',
      events: [
        { type: 'message.started', item: { ...reply('中🙂'), open_text: [0] } },
        { type: 'message.delta', item_id: 'reply', index: 0, from_bytes: 7, delta: ' 好' },
      ],
    }),
  ).toBe('applied');
  const row = session.rows()[0];
  expect(row.value()).toMatchObject({ kind: 'live', item: { content: [{ text: '中🙂 好' }] } });
  expect(session.state()?.history_head).toBeNull();
  expect(
    watch.apply({
      watch_id: '1',
      seq: '2',
      events: [
        { type: 'message.delta', item_id: 'reply', index: 0, from_bytes: 11, delta: '🙂' },
        { type: 'message.delta', item_id: 'reply', index: 0, from_bytes: 15, delta: '。' },
      ],
    }),
  ).toBe('applied');
  expect(row.value().item).toMatchObject({ content: [{ text: '中🙂 好🙂。' }] });
  expect(
    watch.apply({ watch_id: '1', seq: '3', events: [{ type: 'message.ended', item: reply('中🙂 好🙂。') }] }),
  ).toBe('applied');
  expect(session.rows()[0]).toBe(row);
  expect(row.value()).toEqual({ kind: 'committed', item: reply('中🙂 好🙂。') });
  expect(session.state()).toMatchObject({ history_head: '4', tail_closed: false });
});

it('merges a slow fixed-cut page without moving the live head or replacing newer rows', () => {
  const session = createSessionState(scope);
  const watch = session.installSnapshot(snapshot({ history_head: '9007199254740992', queue: emptyQueue }));
  const read = watch.historyRequest()!;
  expect(read).toEqual({ ...scope, through: '9007199254740992' });
  const newer = { ...reply('newer'), position: '9007199254740993' };
  expect(watch.apply({ watch_id: '1', seq: '1', events: [{ type: 'message.ended', item: newer }] })).toBe(
    'applied',
  );
  const sameRow = session.rows()[0];
  const old = { ...input, kind: 'message', position: '9007199254740992' } as const;
  expect(watch.installHistory(read, { items: [old], through: old.position, more: false })).toBe('applied');
  expect(session.rows().map(({ id }) => id)).toEqual(['input', 'reply']);
  expect(session.rows()[1]).toBe(sameRow);
  expect(session.state()?.history_head).toBe(newer.position);
  expect(watch.historyRequest()).toBeUndefined();
});

it('prepends recent history at its original cut without replacing the mounted run or advancing catch-up', () => {
  const session = createSessionState(scope);
  const tool = (id: string, position: string) =>
    ({
      kind: 'tool',
      id,
      position,
      call_id: id,
      name: 'add',
      phase: 'finished',
      preview: '',
      resource: null,
    }) as const;
  const watch = session.installSnapshot(snapshot({ history_head: '9', tail_closed: false }));
  expect(watch.historyRequest()).toEqual({ ...scope, through: '9' });
  watch.installHistory(watch.historyRequest()!, { items: [tool('right', '9')], through: '9', more: true });
  const [mounted] = session.rows();
  const layout = processGroups(session.rows(), session.coverage(), true);
  const obsolete = watch.olderRequest()!;
  expect(obsolete).toEqual({ ...scope, before: '9', through: '9' });
  const resumed = session.installSnapshot(snapshot({ history_head: '16', tail_closed: false }, '2'));
  const page = { items: [tool('left', '3')], through: '9', more: false };
  expect(watch.installHistory(obsolete, page)).toBe('ignored');
  expect(resumed.installHistory(obsolete, page)).toBe('ignored');
  expect(resumed.installHistory(resumed.olderRequest()!, page)).toBe('applied');
  expect(session.rows()[1]).toBe(mounted);
  const merged = processGroups(session.rows(), session.coverage(), true, layout.groups);
  expect(merged.entries.map(({ key }) => key)).toEqual([`process:${mounted.id}`]);
  expect(merged.groups.get(mounted.id)?.members.map(({ id }) => id)).toEqual(['left', 'right']);
  expect(resumed.historyRequest()).toEqual({ ...scope, after: '9', through: '16' });
  expect(session.coverage().ranges).toEqual([
    [0n, 9n],
    [16n, 16n],
  ]);
});

it('settles partial output and publishes retry together, then reconnects and clears it on recovery', () => {
  const session = createSessionState(scope);
  const watch = session.installSnapshot(snapshot());
  expect(watch.apply(claim)).toBe('applied');
  const partial = reply('partial text');
  expect(
    watch.apply({
      watch_id: '1',
      seq: '2',
      events: [{ type: 'message.started', item: { ...partial, open_text: [0] } }],
    }),
  ).toBe('applied');
  const [held, output] = session.rows();
  const second = { attempt: 2, max_attempts: 3, error: { code: 'timeout', message: '模型请求超时' } };
  const third = {
    ...second,
    attempt: 3,
    error: { code: 'provider_unavailable', message: '模型服务暂不可用' },
  };
  const execution = (retry: SessionSnapshot['state']['retry']) => ({
    type: 'execution.updated' as const,
    execution_id: '1',
    held_input_ids: [held.id],
    retry,
  });
  const frames: unknown[] = [];
  createRoot((dispose) => {
    try {
      createComputed(() => frames.push([output.value().kind, session.state()?.retry]));
      expect(
        watch.apply({
          watch_id: '1',
          seq: '3',
          events: [{ type: 'message.ended', item: { ...partial, incomplete: true } }, execution(second)],
        }),
      ).toBe('applied');
      expect(frames).toEqual([
        ['live', null],
        ['committed', second],
      ]);
      expect(session.rows()[0]).toBe(held);
      expect(session.rows()[1]).toBe(output);
      expect(session.state()?.held_input_ids).toEqual([held.id]);
    } finally {
      dispose();
    }
  });
  const reopened = session.installSnapshot(snapshot({ ...session.state()!, retry: third }, '2'));
  expect(session.state()?.retry).toEqual(third);
  expect(reopened.historyRequest()).toBeUndefined();
  expect(watch.apply({ watch_id: '1', seq: '4', events: [execution(second)] })).toBe('ignored');
  expect(session.state()?.retry).toEqual(third);
  expect(
    reopened.apply({
      watch_id: '2',
      seq: '1',
      events: [
        execution(null),
        {
          type: 'message.started',
          item: { ...reply('recovered'), id: 'new-output', position: '5', open_text: [0] },
        },
      ],
    }),
  ).toBe('applied');
  expect(session.state()).toMatchObject({ execution_id: '1', held_input_ids: [held.id], retry: null });
  expect(session.rows().slice(0, 2)).toEqual([held, output]);
  expect(session.rows().map(({ id }) => id)).toEqual([held.id, output.id, 'new-output']);
});

it('replaces a retry with only the durable final error in the same batch', () => {
  const session = createSessionState(scope);
  const retry = { attempt: 2, max_attempts: 2, error: { code: 'timeout', message: '模型请求超时' } };
  const watch = session.installSnapshot(snapshot({ execution_id: '1', held_input_ids: [input.id], retry }));
  const frames: unknown[] = [];
  createRoot((dispose) => {
    try {
      createComputed(() => frames.push([session.state()?.retry, session.rows().map(({ id }) => id)]));
      const final = {
        id: 'final',
        position: '1',
        kind: 'error',
        code: 'provider_unavailable',
        message: '模型服务暂不可用',
      } as const;
      expect(
        watch.apply({
          watch_id: '1',
          seq: '1',
          events: [
            { type: 'error.added', item: final },
            { type: 'execution.updated', execution_id: null, held_input_ids: [], retry: null },
            { type: 'tail.updated', closed: true },
          ],
        }),
      ).toBe('applied');
      expect(frames).toEqual([
        [retry, []],
        [null, ['final']],
      ]);
      expect(session.rows()[0].value()).toEqual({ kind: 'committed', item: final });
    } finally {
      dispose();
    }
  });
});

it('resumes catch-up after the last covered Item and adopts a committed former live row by ID', () => {
  const session = createSessionState(scope);
  const old = { ...input, kind: 'message', position: '1' } as const;
  const first = session.installSnapshot(snapshot({ history_head: '1', queue: emptyQueue }));
  const oldRead = first.historyRequest()!;
  first.installHistory(oldRead, { items: [old], through: '1', more: false });
  expect(
    first.apply({
      watch_id: '1',
      seq: '1',
      events: [{ type: 'message.started', item: { ...reply('中🙂'), open_text: [0] } }],
    }),
  ).toBe('applied');
  const [inputRow, streamed] = session.rows();
  // Even if the transport reuses a watch ID, completions belonging to the old
  // local watch are rejected. Positions 2 and 3 need not have public Items.
  const next = session.installSnapshot(snapshot({ history_head: '9', queue: emptyQueue }));
  expect(first.installHistory(oldRead, { items: [old], through: '1', more: false })).toBe('ignored');
  expect(first.apply({ watch_id: '1', seq: '2', events: [{ type: 'tail.updated', closed: false }] })).toBe(
    'ignored',
  );
  expect(session.rows()[0]).toBe(inputRow);
  expect(session.rows()[1]).toBe(streamed);
  expect(streamed.value().kind).toBe('recovering');
  const read = next.historyRequest()!;
  expect(read).toMatchObject({ after: '1', through: '9' });
  const final = reply('中🙂 completed offline');
  expect(next.installHistory(read, { items: [final], through: '9', more: true })).toBe('applied');
  expect(next.historyRequest()).toMatchObject({ after: '4', through: '9' });
  expect(session.rows()[1]).toBe(streamed);
  expect(streamed.value()).toEqual({ kind: 'committed', item: final });
  const error = {
    id: 'error',
    position: '9',
    kind: 'error',
    code: 'execution_failed',
    message: 'Execution failed.',
  } as const;
  expect(next.installHistory(next.historyRequest()!, { items: [error], through: '9', more: false })).toBe(
    'applied',
  );
  expect(session.rows().map(({ id }) => id)).toEqual(['input', 'reply', 'error']);
  expect(next.historyRequest()).toBeUndefined();
});

it.each(['wrong byte offset', 'closed slot'] as const)(
  'rejects a delta with a %s without publishing earlier events in its batch',
  (invalid) => {
    const session = createSessionState(scope);
    const open = {
      ...snapshot({ queue: emptyQueue, tail_closed: false }),
      live_items: [{ ...reply('中🙂'), open_text: [0] as const }],
    };
    const watch = session.installSnapshot(open);
    let seq = '1';
    if (invalid === 'closed slot') {
      expect(
        watch.apply({
          watch_id: '1',
          seq,
          events: [{ type: 'message.updated', item: { ...reply('中🙂'), open_text: [] } }],
        }),
      ).toBe('applied');
      seq = '2';
    }
    const baseline = session.rows()[0].value();
    expect(
      watch.apply({
        watch_id: '1',
        seq,
        events: [
          { type: 'tail.updated', closed: true },
          {
            type: 'message.delta',
            item_id: 'reply',
            index: 0,
            from_bytes: invalid === 'closed slot' ? 7 : 3,
            delta: 'ignored',
          },
        ],
      }),
    ).toBe('reopen');
    expect(session.state()?.tail_closed).toBe(false);
    expect(session.rows()[0].value()).toBe(baseline);
  },
);

it('rejects a history request created by another watch even when its fixed cut is identical', () => {
  const session = createSessionState(scope);
  const opening = snapshot({ history_head: '1', queue: emptyQueue });
  const first = session.installSnapshot(opening);
  const oldRead = first.historyRequest()!;
  const next = session.installSnapshot(opening);
  const currentRead = next.historyRequest()!;
  expect(currentRead).toEqual(oldRead);
  const page = { items: [{ ...input, kind: 'message', position: '1' }], through: '1', more: false } as const;
  expect(next.installHistory(oldRead, page)).toBe('ignored');
  expect(session.rows()).toEqual([]);
  expect(next.installHistory(currentRead, page)).toBe('applied');
});

it('replaces the reasoning preview and settles the same Item without duplicating it on history replay', () => {
  const session = createSessionState(scope);
  const running = {
    kind: 'reasoning',
    id: 'thought',
    position: '2',
    phase: 'running',
    preview: 'old',
    elapsed_seconds: 0,
  } as const;
  const watch = session.installSnapshot(snapshot());
  expect(
    watch.apply({ watch_id: '1', seq: '1', events: [{ type: 'reasoning.started', item: running }] }),
  ).toBe('applied');
  const row = session.rows()[0];
  const resumed = session.installSnapshot({
    ...snapshot({}, '2'),
    live_items: [{ ...running, preview: 'snapshot preview' }],
  });
  expect(session.rows()[0]).toBe(row);
  expect(row.value().item).toMatchObject({ preview: 'snapshot preview' });
  expect(
    resumed.apply({
      watch_id: '2',
      seq: '1',
      events: [
        { type: 'reasoning.progress', item_id: 'thought', preview: 'replacement', elapsed_seconds: 3 },
      ],
    }),
  ).toBe('applied');
  expect(row.value().item).toEqual({ ...running, preview: 'replacement', elapsed_seconds: 3 });
  expect(session.state()?.history_head).toBeNull();
  const finished = { ...running, phase: 'incomplete', preview: 'terminal', elapsed_seconds: 4 } as const;
  const offline = session.installSnapshot(snapshot({ history_head: '2' }, '3'));
  expect(row.value().kind).toBe('recovering');
  expect(
    offline.installHistory(offline.historyRequest()!, { items: [finished], through: '2', more: false }),
  ).toBe('applied');
  expect(session.rows()).toEqual([row]);
  expect(row.value()).toEqual({ kind: 'committed', item: finished });
});

it('preserves a tool row across progress, confirmation and reconnect without sealing the tail', () => {
  const session = createSessionState(scope);
  const tool = {
    kind: 'tool',
    id: 'tool',
    position: '5',
    call_id: 'call-1',
    name: 'sum',
    phase: 'preparing',
    preview: 'waiting',
    resource: null,
  } as const;
  const watch = session.installSnapshot(snapshot({ tail_closed: false }));
  expect(watch.apply({ watch_id: '1', seq: '1', events: [{ type: 'tool.started', item: tool }] })).toBe(
    'applied',
  );
  const row = session.rows()[0];
  expect(
    watch.apply({
      watch_id: '1',
      seq: '2',
      events: [
        {
          type: 'tool.progress',
          item_id: tool.id,
          phase: 'running',
          preview: 'new preview',
        },
      ],
    }),
  ).toBe('applied');
  expect(row.value().item).toEqual({ ...tool, phase: 'running', preview: 'new preview' });
  const done = { ...tool, phase: 'finished', preview: 'done' } as const;
  expect(watch.apply({ watch_id: '1', seq: '3', events: [{ type: 'tool.ended', item: done }] })).toBe(
    'applied',
  );
  session.installSnapshot(snapshot({ tail_closed: false, history_head: '5' }, '2'));
  expect(session.rows()).toEqual([row]);
  expect(row.value()).toEqual({ kind: 'committed', item: done });
  expect(session.state()).toMatchObject({ history_head: '5', tail_closed: false });
});

it('does not join sparse tool rows across a missing page or seal at its edge', () => {
  const session = createSessionState(scope);
  const older = {
    kind: 'tool',
    id: 'older',
    position: '2',
    call_id: 'old',
    name: 'add',
    phase: 'finished',
    preview: 'older',
    resource: null,
  } as const;
  const newer = {
    ...older,
    id: 'newer',
    call_id: 'new',
    position: '9',
    phase: 'running',
    preview: 'newer',
  } as const;
  const first = session.installSnapshot(snapshot({ tail_closed: false }));
  expect(first.apply({ watch_id: '1', seq: '1', events: [{ type: 'tool.ended', item: older }] })).toBe(
    'applied',
  );
  const resumed = session.installSnapshot({
    ...snapshot({ history_head: '8', tail_closed: false }, '2'),
    live_items: [newer],
  });
  const view = () =>
    [...processGroups(session.rows(), session.coverage(), true).groups.values()].map(
      ({ members, sealed, partial, executionClosed }) => [
        members.map(({ id }) => id),
        sealed,
        partial,
        executionClosed,
      ],
    );
  expect(view()).toEqual([
    [['older'], false, false, false],
    [['newer'], false, true, false],
  ]);
  const gap = { ...older, id: 'gap', position: '5', call_id: 'gap' };
  const boundary = { ...reply(''), position: '8', break_before: true } as const;
  expect(resumed.installHistory(resumed.historyRequest()!, { items: [gap], through: '8', more: true })).toBe(
    'applied',
  );
  expect(view()).toEqual([
    [['older', 'gap'], false, false, false],
    [['newer'], false, true, false],
  ]);
  expect(
    resumed.installHistory(resumed.historyRequest()!, { items: [boundary], through: '8', more: false }),
  ).toBe('applied');
  expect(view()).toEqual([
    [['older', 'gap'], true, false, true],
    [['newer'], false, false, false],
  ]);
  expect(
    resumed.apply({
      watch_id: '2',
      seq: '1',
      events: [
        { type: 'tool.ended', item: { ...newer, phase: 'cancelled' } },
        { type: 'tail.updated', closed: true },
      ],
    }),
  ).toBe('applied');
  expect(view()).toEqual([
    [['older', 'gap'], true, false, true],
    [['newer'], true, false, true],
  ]);
});

it('seals before a break marker on a tool or reasoning Item', () => {
  const session = createSessionState(scope);
  const tool = {
    kind: 'tool',
    id: 'first',
    position: '2',
    call_id: 'first',
    name: 'add',
    phase: 'finished',
    preview: 'done',
    resource: null,
  } as const;
  const next = { ...tool, id: 'next', position: '5', call_id: 'next', break_before: true } as const;
  const reason = {
    kind: 'reasoning',
    id: 'reason',
    position: '9',
    phase: 'running',
    preview: 'Preview',
    elapsed_seconds: 1,
    break_before: true,
  } as const;
  const watch = session.installSnapshot(snapshot({ tail_closed: false }));
  expect(
    watch.apply({
      watch_id: '1',
      seq: '1',
      events: [
        { type: 'tool.ended', item: tool },
        { type: 'tool.ended', item: next },
        { type: 'reasoning.started', item: reason },
      ],
    }),
  ).toBe('applied');
  const { groups } = processGroups(session.rows(), session.coverage(), true);
  expect([...groups.values()].map((group) => [group.members.map(({ id }) => id), group.sealed])).toEqual([
    [['first'], true],
    [['next'], true],
    [['reason'], false],
  ]);
});

it.each(['finished', 'failed', 'cancelled'] as const)(
  'recovers a %s Summary by ID from fixed-cut history after missing settlement',
  (phase) => {
    const session = createSessionState(scope);
    const original = { ...input, kind: 'message', position: '1' } as const;
    const live = {
      kind: 'summary',
      id: 'compact',
      position: '4',
      phase: 'running',
      preview: 'Compacting context',
    } as const;
    session.installSnapshot({
      ...snapshot({ history_head: '1', queue: emptyQueue, tail_closed: false }),
      live_items: [live],
    });
    const row = session.rows()[0];
    expect(row.value()).toEqual({ kind: 'live', item: live });
    const resumed = session.installSnapshot(snapshot({ history_head: '4', queue: emptyQueue }, '2'));
    expect(row.value()).toEqual({ kind: 'recovering', item: live });
    const request = resumed.historyRequest();
    expect(request).toEqual({ ...scope, through: '4' });
    const ended = { ...live, phase, preview: `Compaction ${phase}` };
    expect(resumed.installHistory(request!, { items: [original, ended], through: '4', more: false })).toBe(
      'applied',
    );
    expect(session.rows().map(({ id }) => id)).toEqual(['input', 'compact']);
    expect(session.rows()[1]).toBe(row);
    expect(row.value()).toEqual({ kind: 'committed', item: ended });
  },
);

const workspaceContext = {
  kind: 'context',
  id: 'workspace',
  position: '2',
  text: '项目指令已更新',
} as const;

it('keeps a committed Context once by ID across replay and fixed-cut reconnect', () => {
  const session = createSessionState(scope);
  const first = session.installSnapshot(snapshot());
  expect(first.apply(claim)).toBe('applied');
  const frame = {
    watch_id: '1',
    seq: '2',
    events: [{ type: 'context.added', item: workspaceContext }],
  } as const;
  expect(first.apply(frame)).toBe('applied');
  const [user, context] = session.rows();
  expect(context.value()).toEqual({ kind: 'committed', item: workspaceContext });
  expect(first.apply(frame)).toBe('ignored');
  const next = session.installSnapshot(snapshot({ history_head: '4', queue: emptyQueue }, '2'));
  const read = next.historyRequest()!;
  expect(read).toEqual({ ...scope, after: '2', through: '4' });
  expect(
    next.installHistory(read, { items: [reply('Workspace observed.')], through: '4', more: false }),
  ).toBe('applied');
  expect(session.rows().map(({ id }) => id)).toEqual(['input', 'workspace', 'reply']);
  expect(session.rows()[0]).toBe(user);
  expect(session.rows()[1]).toBe(context);
  expect(first.apply(frame)).toBe('ignored');

  const fresh = createSessionState(scope);
  const history = fresh.installSnapshot(snapshot({ history_head: '4', queue: emptyQueue }));
  const items = [
    { ...input, kind: 'message', position: '1' } as const,
    workspaceContext,
    reply('Workspace observed.'),
  ];
  expect(history.installHistory(history.historyRequest()!, { items, through: '4', more: false })).toBe(
    'applied',
  );
  expect(fresh.rows().map((row) => row.value().item)).toEqual(items);
});

it('shows missing statistics only when the loaded facts warrant them', () => {
  const session = createSessionState(scope);
  const watch = session.installSnapshot(snapshot({ tail_closed: false }));
  const committed = (
    id: string,
    position: string,
    name: string,
    phase: 'finished' | 'failed' | 'cancelled',
  ) =>
    ({
      type: 'tool.ended',
      item: {
        kind: 'tool',
        id,
        position,
        call_id: id,
        name,
        phase,
        preview: './claimed-target',
        resource: null,
      },
    }) as const;
  const labels = () =>
    [...processGroups(session.rows(), session.coverage(), true).groups.values()].map(processLabels);
  expect(
    watch.apply({
      watch_id: '1',
      seq: '1',
      events: [
        committed('failed', '1', 'edit', 'failed'),
        committed('cancelled', '2', 'write', 'cancelled'),
        { type: 'message.ended', item: reply('Intermediate answer') },
        committed('success', '5', 'write', 'finished'),
      ],
    }),
  ).toBe('applied');
  expect(labels()).toEqual([['2 次工具调用'], ['1 次工具调用', '编辑文件数未知']]);
  expect(watch.apply({ watch_id: '1', seq: '2', events: [{ type: 'tail.updated', closed: true }] })).toBe(
    'applied',
  );
  expect(labels()).toEqual([['2 次工具调用'], ['1 次工具调用', '编辑文件数未知', '执行耗时未知']]);
});

it.each([true, false])(
  'preserves Tool/Context/Tool order and only splits at a break marker (%s)',
  (boundary) => {
    const session = createSessionState(scope);
    const watch = session.installSnapshot(snapshot({ tail_closed: false }));
    const tool = {
      kind: 'tool',
      id: 'first',
      position: '1',
      call_id: 'first',
      name: 'add',
      phase: 'finished',
      preview: 'Add two integers',
      resource: null,
    } as const;
    const item = boundary ? { ...workspaceContext, break_before: true as const } : workspaceContext;
    expect(
      watch.apply({
        watch_id: '1',
        seq: '1',
        events: [
          { type: 'tool.ended', item: tool },
          { type: 'context.added', item },
          { type: 'tool.ended', item: { ...tool, id: 'next', position: '3', call_id: 'next' } },
        ],
      }),
    ).toBe('applied');
    const { groups } = processGroups(session.rows(), session.coverage(), true);
    expect(
      [...groups.values()].map(({ members, sealed, running }) => [
        members.map(({ id }) => id),
        sealed,
        running,
      ]),
    ).toEqual(
      boundary
        ? [
            [['first'], true, false],
            [['workspace', 'next'], false, true],
          ]
        : [[['first', 'workspace', 'next'], false, true]],
    );
  },
);

it('keeps agent handoffs and their work together until an external input or a gap', () => {
  const session = createSessionState(scope);
  const watch = session.installSnapshot(snapshot({ history_head: '9', tail_closed: false }));
  const agent = {
    ...input,
    kind: 'message',
    id: 'agent',
    position: '2',
    source: { kind: 'agent', session_id: 'peer', item_id: 'source' },
  } as const;
  const report = {
    ...agent,
    id: 'report',
    position: '5',
    break_before: true,
    source: {
      kind: 'agent_finished',
      session_id: 'child',
      execution_id: 'run',
      result: { kind: 'cancelled' },
    },
  } as const;
  const tool = {
    kind: 'tool',
    id: 'tool',
    position: '3',
    name: 'read',
    phase: 'finished',
    call_id: 'read',
    preview: 'file',
    resource: null,
  } as const;
  const items = [
    { ...input, kind: 'message', position: '1' },
    agent,
    tool,
    reply('intermediate'),
    report,
    { ...tool, id: 'next-tool', position: '6' },
    { ...reply('final'), id: 'final', position: '7' },
    {
      ...input,
      id: 'timer',
      kind: 'message',
      position: '8',
      break_before: true,
      source: { kind: 'scheduled_task', schedule_id: 'timer', scheduled_at: '1796601600000' },
    },
    { ...agent, id: 'last', position: '9' },
  ] as const;
  expect(
    watch.installHistory(watch.historyRequest()!, {
      items,
      more: false,
      through: '9',
      elapsed_before: [
        ['5', 42000],
        ['8', 2000],
      ],
    }),
  ).toBe('applied');
  const coverage = { ...session.coverage(), closedTails: [4n], elapsedAt: new Map([[4n, 42000]]) };
  const previous = processGroups(session.rows().slice(0, 4), coverage, false);
  expect(previous.entries.at(-1)?.key).toBe('item:reply');
  const live = processGroups(session.rows().slice(0, 6), coverage, true, previous.groups);
  expect(live.entries.map((entry) => entry.key)).toEqual(['item:input', 'process:agent']);
  expect(live.groups.get('agent')?.running).toBe(true);
  const layout = processGroups(session.rows(), coverage, true, live.groups);
  expect(layout.entries.map((entry) => entry.key)).toEqual([
    'item:input',
    'process:agent',
    'item:final',
    'item:timer',
    'process:last',
  ]);
  const first = layout.groups.get('agent')!;
  expect(first.members.map((row) => row.id)).toEqual(['agent', 'tool', 'reply', 'report', 'next-tool']);
  expect(processLabels(first)).toEqual(['2 条协作消息', '2 次工具调用', '耗时 44s']);
  expect(layout.groups.get('last')?.running).toBe(true);
  const divided = processGroups(
    session.rows(),
    {
      ranges: [
        [0n, 4n],
        [5n, 9n],
      ],
      closedTails: [],
    },
    true,
  );
  expect(divided.entries.map((entry) => entry.key)).toContain('item:reply');
  expect(divided.groups.get('report')?.members.map((row) => row.id)).toEqual(['report', 'next-tool']);
});

it('projects the same stored duration after live completion, cold open, and historical paging', () => {
  const tool = {
    kind: 'tool',
    id: 'tool',
    position: '1',
    call_id: 'call',
    name: 'read',
    phase: 'finished',
    preview: '',
    resource: null,
  } as const;
  const live = createSessionState(scope);
  const watch = live.installSnapshot(snapshot({ tail_closed: false }));
  expect(
    watch.apply({
      watch_id: '1',
      seq: '1',
      events: [
        { type: 'tool.ended', item: tool },
        { type: 'tail.updated', closed: true },
        { type: 'execution.elapsed', elapsed_ms: 3100 },
      ],
    }),
  ).toBe('applied');
  const current = createSessionState(scope);
  const cold = current.installSnapshot(snapshot({ history_head: tool.position, tail_elapsed_ms: 3100 }));
  expect(
    cold.installHistory(cold.historyRequest()!, { items: [tool], through: tool.position, more: false }),
  ).toBe('applied');
  const later = createSessionState(scope);
  const next = { ...input, kind: 'message', position: '7', break_before: true } as const;
  const page = later.installSnapshot(snapshot({ history_head: next.position, tail_closed: false }));
  expect(
    page.installHistory(page.historyRequest()!, {
      items: [tool, next],
      through: next.position,
      more: false,
      elapsed_before: [[next.position, 3100]],
    }),
  ).toBe('applied');
  for (const session of [live, current, later]) {
    const group = processGroups(session.rows(), session.coverage(), false).groups.get(tool.id)!;
    expect(group.elapsedMs).toBe(3100);
    expect(processLabels(group)).toEqual(['1 次工具调用', '耗时 3s']);
  }
});

it('fills through an item from a rejected batch when reopening', () => {
  const session = createSessionState(scope);
  const watch = session.installSnapshot(snapshot());
  expect(
    watch.apply({
      watch_id: '1',
      seq: '1',
      events: [
        { type: 'message.ended', item: reply('missing') },
        { type: 'execution.elapsed', elapsed_ms: 200 },
      ],
    }),
  ).toBe('reopen');
  expect(session.rows()).toHaveLength(0);
  const next = session.installSnapshot(snapshot({ history_head: '4' }, '2'));
  expect(next.historyRequest()).toEqual({ ...scope, through: '4' });
});
