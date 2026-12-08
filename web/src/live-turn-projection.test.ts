import type { ScopeFacts } from './state';
import { expect, it } from 'vite-plus/test';
import { SessionDirectory as Projection } from './state';
import type { ItemOverview, HistoryWindow, TurnView } from './protocol';

// A direct window introduces the running Turn before its live previews arrive.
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
  const range: HistoryWindow = {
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
  facts.installMetadata({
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
        child_count: 0,
      },
    ],
    branches: [],
  } satisfies ScopeFacts);
  facts.content('s').observe();
  facts.content('s').installHistory({ range, turns: [previous], items: [] });
  facts.content('s').installHistory({
    range: { ...range, turn_ids: [running.id], visible_ends: [null] },
    turns: [running],
    items: [input],
  });
  facts.content('s').installItemOverviews([output]);
  expect(
    facts
      .content('s')
      .history()
      .map((turn) => turn.id),
  ).toEqual(['previous', 'live']);
  expect(
    facts
      .content('s')
      .visibleItemsFor('b', 'live')
      .map((item) => item.id),
  ).toEqual(['input', 'output']);
  facts.content('s').trim();
  expect(
    facts
      .content('s')
      .visibleItemsFor('b', 'live')
      .map((item) => item.id),
  ).toEqual(['input', 'output']);
  const current = facts.sessions.get('s')!;
  facts.putSession({ ...current, selected_branch_id: 'other' });
  expect(facts.content('s').history()).toEqual([]);
  expect(facts.content('s').visibleItemsFor('other', 'live')).toEqual([]);
  facts.putSession(current);
  facts.content('s').installHistoryTurn({
    range: { ...range, turn_ids: [running.id], visible_ends: [{ kind: 'end_of_turn', turn_id: 'live' }] },
    turns: [
      {
        ...running,
        state: {
          ...previous.state,
          parent: { kind: 'end_of_turn', turn_id: 'previous' },
        } as TurnView['state'],
      },
    ],
    items: [],
  });
  expect(
    facts
      .content('s')
      .history()
      .map((turn) => turn.id),
  ).toEqual(['previous', 'live']);
  expect(
    facts
      .content('s')
      .visibleItemsFor('b', 'live')
      .map((item) => item.id),
  ).toEqual(['input', 'output']);
  facts.releaseObservation('s', false);
  expect(facts.content('s').history()).toEqual([]);
});
