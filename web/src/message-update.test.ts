import { describe, expect, it } from 'vite-plus/test';
import { SessionDirectory as Projection } from './state';
import type { ItemOverview } from './protocol';

const overview = (
  body: ItemOverview['body'],
  durability: ItemOverview['durability'] = 'temporary',
): ItemOverview => ({ id: 'item', turn_id: 'turn', position: 0, durability, body });
function install(facts: Projection, item: ItemOverview) {
  return facts.content('session').installItemOverviews([item]);
}
function projection() {
  const facts = new Projection();
  facts.reader().use('session', ['turn']);
  return facts;
}

describe('atomic item updates', () => {
  it('separates assistant text changes from placement and visibility changes', () => {
    const facts = projection();
    const body: Extract<ItemOverview['body'], { kind: 'message' }> = {
      kind: 'message',
      source: { kind: 'assistant' },
      content: [{ kind: 'text', text: '中🙂', truncated: false }],
      submission: null,
      reply_to: null,
      has_detail: false,
    };
    const first = overview(body);
    const next = overview({ ...body, content: [{ kind: 'text', text: '中🙂再见', truncated: false }] });
    expect(install(facts, first)).toBe('structure');
    expect(install(facts, next)).toBe('body');
    expect(facts.content('session').items.get(first.id)).toBe(next);

    const usage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
    facts.putSession({
      id: 'session',
      project_id: 'p',
      workspace_id: 'p',
      parent_id: null,
      root_id: 'session',
      selected_branch_id: 'branch',
      name: 'Session',
      title: null,
      model: '',
      profile: null,
      archived: false,
      revision: '1',
      origin: null,
      created_at: '',
      updated_at: '',
      active_turn_id: 'turn',
      active_started_at: '',
      last_result: null,
      queued: 0,
      dispatch_enabled: true,
      bot_enabled: null,
      stopping: false,
      usage,
      current_step: null,
      child_count: 0,
    });
    facts.content('session').installHistory({
      range: {
        branch_id: 'branch',
        turn_ids: ['turn'],
        visible_cursor: null,
        visible_ends: [null],
        messages_complete: false,
        before: null,
        after: null,
      },
      turns: [
        {
          id: 'turn',
          session_id: 'session',
          branch_id: 'branch',
          has_output: true,
          created_at: '',
          state: {
            kind: 'running',
            execution: 'conversation',
            parent: null,
            started_at: '',
            usage,
            consumed_through: null,
          },
        },
      ],
      items: [],
    });
    expect(install(facts, next)).toBe('structure');
    expect(facts.content('session').visibleItemsFor('branch', 'turn')).toEqual([next]);
    expect(install(facts, next)).toBe('body');
    for (const changed of [
      { ...next, position: 1 },
      { ...next, turn_id: 'different-turn' },
      overview({ ...body, content: [] }),
      overview({ ...body, source: { kind: 'user' } }),
    ]) {
      expect(install(facts, changed)).toBe('structure');
      install(facts, next);
    }
  });

  it('only invalidates reasoning placement when its phase or location changes', () => {
    const facts = projection();
    const body = { kind: 'reasoning', text: 'first', elapsed_seconds: 0, finished: false } as const;
    expect(install(facts, overview(body))).toBe('structure');
    expect(install(facts, overview({ ...body, text: 'first second' }))).toBe('body');
    expect(install(facts, overview({ ...body, finished: true }))).toBe('structure');
  });

  it('keeps zero-second finished reasoning in the overview without downloading details', () => {
    const facts = projection();
    install(facts, overview({ kind: 'reasoning', text: '思考🙂', elapsed_seconds: 0, finished: true }));
    expect(facts.content('session').items.get('item')?.body).toMatchObject({
      text: '思考🙂',
      elapsed_seconds: 0,
      finished: true,
    });
  });
  it('preserves untouched item identity when another item changes', () => {
    const facts = projection(),
      first = overview({ kind: 'context', text: 'one' }, 'confirmed');
    install(facts, first);
    install(facts, { ...first, id: 'other', position: 1 });
    expect(facts.content('session').items.get('item')).toBe(first);
  });
  it('finishes a tool with metadata without downloading its input or output', () => {
    const facts = projection();
    install(
      facts,
      overview({
        kind: 'tool',
        name: 'bash',
        description: 'pwd',
        call_id: 'call',
        phase: 'finished',
        resource: null,
        waiting_for_agent: false,
      }),
    );
    expect(facts.content('session').items.get('item')?.body).toMatchObject({
      kind: 'tool',
      phase: 'finished',
    });
  });
});
