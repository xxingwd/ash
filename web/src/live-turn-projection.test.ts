import { expect, it } from 'vite-plus/test';
import { Projection } from './state';
import type { Change, ItemOverview, Snapshot, TurnHistoryRange, TurnView } from './protocol';

// The live wire delivers a new turn lease and a distinct input baseline lease,
// followed by item updates, rather than appending them to the snapshot range.
it('keeps a started turn and its streamed items visible on the selected branch', () => {
  const facts = new Projection();
  const usage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
  const previous: TurnView = {
    id: 'previous',
    session_id: 's',
    branch_id: 'b',
    created_at: '1',
    state: {
      kind: 'finished',
      execution: 'conversation',
      parent: null,
      started_at: '',
      finished_at: '',
      result: { kind: 'yielded' },
      usage,
      consumed_through: null,
    },
    has_output: false,
  };
  const running: TurnView = {
    ...previous,
    id: 'live',
    created_at: '2',
    state: {
      kind: 'running',
      execution: 'conversation',
      parent: { kind: 'end_of_turn', turn_id: 'previous' },
      started_at: '',
      usage,
      consumed_through: null,
    },
  };
  const range: TurnHistoryRange = {
    range_id: 'history',
    branch_id: 'b',
    visible_cursor: { kind: 'end_of_turn', turn_id: 'previous' },
    visible_ends: [{ kind: 'end_of_turn', turn_id: 'previous' }],
    messages_complete: true,
    turn_ids: ['previous'],
    before: null,
    after: null,
  };
  const input: ItemOverview = {
    id: 'input',
    turn_id: 'live',
    position: 0,
    durability: 'confirmed',
    body: {
      kind: 'message',
      source: { kind: 'user' },
      content: [{ kind: 'text', text: 'hold', truncated: false }],
      submission: null,
      reply_to: null,
      has_detail: false,
    },
  };
  const output: ItemOverview = {
    ...input,
    id: 'output',
    position: 2,
    durability: 'temporary',
    body: {
      kind: 'message',
      submission: null,
      reply_to: null,
      has_detail: false,
      source: { kind: 'assistant' },
      content: [{ kind: 'text', text: 'Held prefix 😀', truncated: false }],
    },
  };
  facts.install({
    scope: { kind: 'session', session_id: 's' },
    projects: [],
    sessions: [
      {
        id: 's',
        project_id: 'p',
        workspace_id: 'p',
        parent_id: null,
        root_id: 's',
        selected_branch_id: 'b',
        name: 's',
        title: null,
        model: '',
        profile: null,
        archived: false,
        revision: '1',
        origin: null,
        created_at: '',
        updated_at: '',
        active_turn_id: null,
        active_started_at: null,
        last_result: null,
        queued: 0,
        dispatch_enabled: true,
        bot_enabled: null,
        stopping: false,
        usage,
        current_step: null,
      },
    ],
    branches: [],
    turns: [previous],
    items: [],
    history: range,
    queue_next: null,
    queue_range_id: null,
    communications: { entries: [], before: null },
  } satisfies Snapshot);
  const events: Change[] = [
    { kind: 'turn_baseline', range_id: 'new-turn-range', turn: running },
    { kind: 'item_baseline', range_id: 'separate-input-range', item: input },
    { kind: 'item_update', update: { session_id: 's', turn_id: 'live', item: output } },
  ];
  for (const event of events) facts.apply(event);
  expect(facts.history('s').map((turn) => turn.id)).toEqual(['previous', 'live']);
  expect(facts.visibleItemsFor('s', 'b', 'live').map((item) => item.id)).toEqual(['input', 'output']);
  facts.trim();
  expect(facts.visibleItemsFor('s', 'b', 'live').map((item) => item.id)).toEqual(['input', 'output']);
  const current = facts.sessions.get('s')!;
  facts.apply({ kind: 'session', view: { ...current, selected_branch_id: 'other' } });
  expect(facts.history('s')).toEqual([]);
  expect(facts.visibleItemsFor('s', 'other', 'live')).toEqual([]);
  facts.apply({ kind: 'session', view: current });
  facts.apply({
    kind: 'turn_update',
    update: {
      session_id: 's',
      turn_id: 'live',
      state: { ...previous.state, parent: { kind: 'end_of_turn', turn_id: 'previous' } } as TurnView['state'],
      has_output: null,
    },
  });
  expect(facts.history('s').map((turn) => turn.id)).toEqual(['previous', 'live']);
  expect(facts.visibleItemsFor('s', 'b', 'live').map((item) => item.id)).toEqual(['input', 'output']);
  facts.releaseObservation('s');
  expect(facts.history('s')).toEqual([]);
});
